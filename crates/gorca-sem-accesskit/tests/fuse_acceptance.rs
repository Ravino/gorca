#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::single_range_in_vec_init,
    clippy::reversed_empty_ranges,
    clippy::cast_possible_truncation,
    clippy::default_trait_access,
    clippy::assertions_on_constants
)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! Acceptance of the AccessKit golden records through `gorca-fuse` with the `accesskit` profile
//! bundle (ADR-0014 sections 7.3 and 13.1): role/name/flags/rare text, unknown vs absent groups,
//! secret mark, unknown role, and incremental verification.

mod common;

use std::sync::Arc;

use common::*;
use gorca_fuse::{
    Budget, Input, Ivm, NoPatches, NodeIdx, PrimarySlot, Profile, QuirkSet, Rules, Val, Write,
    parse_inexpressible, parse_pi, rare_write,
};
use gorca_model::sem::{
    Avail, Check, Group, NameFrom, Press, ProvCode, SemFlags, SemRole, SrcRecord,
};
use gorca_sem_accesskit::{
    LivePoliteness, LiveProps, LiveRelevant, NodeId, NodeUpdate, TreeId, TreeState, TreeUpdate,
    normalise, profile_tables, raw_role_hash,
};

const P0: PrimarySlot = PrimarySlot::P0;

fn writes_of(rec: &SrcRecord) -> Vec<Write> {
    let s = &rec.sem;
    Group::ALL
        .iter()
        .filter(|g| rec.known.has(**g))
        .map(|g| match *g {
            Group::Role => Write::Val(Val::Role(s.role)),
            Group::Name => match &rec.name {
                Some(n) if !n.is_empty() => Write::Val(Val::Name(Arc::clone(n))),
                _ => Write::Absent(Group::Name),
            },
            Group::Description => match s.description() {
                Some(d) if !d.is_empty() => Write::Val(Val::Description(Arc::from(d))),
                _ => Write::Absent(Group::Description),
            },
            Group::Check => Write::Val(Val::Check(s.check)),
            Group::Press => Write::Val(Val::Press(s.press)),
            Group::Expand => Write::Val(Val::Expand(s.expand)),
            Group::Select => Write::Val(Val::Select(s.select)),
            Group::Current => Write::Val(Val::Current(s.current)),
            Group::Invalid => Write::Val(Val::Invalid(s.invalid)),
            Group::Popup => Write::Val(Val::Popup(s.popup)),
            Group::Avail => Write::Val(Val::Avail(s.avail)),
            Group::Flags => Write::Val(Val::Flags(s.flags)),
            Group::Level if s.level == 0 => Write::Absent(Group::Level),
            Group::Level => Write::Val(Val::Level(s.level)),
            Group::SetPos => s
                .pos
                .map_or(Write::Absent(Group::SetPos), |p| Write::Val(Val::SetPos(p))),
            Group::Grid => s
                .grid
                .map_or(Write::Absent(Group::Grid), |p| Write::Val(Val::Grid(p))),
            Group::Live => Write::Val(Val::Live(s.live)),
            Group::Orientation => Write::Val(Val::Orientation(s.orientation)),
            Group::Sort => Write::Val(Val::Sort(s.sort)),
            Group::RoleDescription
            | Group::Placeholder
            | Group::KeyShortcuts
            | Group::ValueText
            | Group::ErrorText
            | Group::NameFrom
            | Group::ContentDescriptionAnnotation
            | Group::ContentImageAltAnnotation => rare_write(s, *g).unwrap_or(Write::Absent(*g)),
        })
        .collect()
}

fn accesskit_profile() -> (Profile, QuirkSet) {
    let tables = profile_tables();
    let q = QuirkSet::parse(tables.quirks).expect("quirks");
    let pi = parse_pi(tables.pi).expect("pi");
    let inex = parse_inexpressible(tables.inexpressible).expect("inexpressible");
    let mut p = Profile::new(&[P0], Rules::aria());
    pi.apply(&mut p);
    p.inexpressible = inex;
    (p, q)
}

fn replay(name: &str) -> (Ivm<QuirkSet, NoPatches>, TreeState) {
    let u = fixture_update(name);
    let mut st = TreeState::new();
    let applied = st.apply(&u, &limits()).expect("fixture applies");
    let ids: Vec<u64> = applied.nodes.iter().map(|c| c.id.0).collect();
    let (profile, quirks) = accesskit_profile();
    let mut e = Ivm::new(profile, quirks, NoPatches);
    let mut inputs = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let idx = NodeIdx(u32::try_from(i).unwrap());
        e.add_node(idx, if i == 0 { None } else { Some(NodeIdx(0)) })
            .expect("add node");
        let view = st.node(applied.tree, NodeId(*id)).expect("node view");
        let rec = normalise(&view);
        inputs.push(Input::Life {
            node: idx,
            src: P0,
            seq: 1,
            alive: true,
        });
        for w in writes_of(&rec) {
            inputs.push(Input::Obs {
                node: idx,
                src: P0,
                seq: 1,
                write: w,
            });
        }
    }
    if ids.len() > 1 {
        let children: Vec<NodeIdx> = (1..ids.len())
            .map(|i| NodeIdx(u32::try_from(i).unwrap()))
            .collect();
        e.set_children(NodeIdx(0), &children).expect("children");
    }
    e.apply(inputs);
    e.run(Budget::UNLIMITED);
    (e, st)
}

#[test]
fn golden_window_records_fuse_under_the_accesskit_profile() {
    let (e, _st) = replay("window.json");
    e.verify().expect("incremental equals scratch");

    let root = e.entry_view(NodeIdx(0)).expect("root entry");
    assert_eq!(root.sem.role, SemRole::Window);
    assert_eq!(root.name.as_deref(), Some("Demo window"));
    assert_eq!(root.sem.avail, Avail::NotApplicable);
    assert!(!root.known.has(Group::Live));

    let button = e.entry_view(NodeIdx(1)).expect("button entry");
    assert_eq!(button.sem.role, SemRole::Button);
    assert_eq!(button.name.as_deref(), Some("Close"));
    assert_eq!(button.sem.press, Press::NotToggle);
    assert_eq!(button.sem.avail, Avail::Enabled);
    assert!(button.sem.flags.contains(SemFlags::FOCUSABLE));
    assert!(button.sem.flags.contains(SemFlags::CLICKABLE));
    assert!(button.known.has(Group::Name));
    assert!(button.known.has(Group::Flags));
    assert!(!button.known.has(Group::Live));

    let check = e.entry_view(NodeIdx(2)).expect("check entry");
    assert_eq!(check.sem.role, SemRole::Checkbox);
    assert_eq!(check.name.as_deref(), Some("Enable notifications"));
    assert_eq!(check.sem.check, Check::On);
    assert_eq!(check.sem.press, Press::NotToggle);
    assert_eq!(check.sem.name_from, NameFrom::Content);

    let input = e.entry_view(NodeIdx(3)).expect("input entry");
    assert_eq!(input.sem.role, SemRole::TextBox);
    assert_eq!(input.name.as_deref(), Some("Name"));
    // The record carries level 2, but FUSE repair canonicalises an inapplicable level on a
    // TextBox to 0 (Rules::aria level roles are heading/listitem/row/treeitem).
    assert_eq!(input.sem.level, 0);
    assert_eq!(input.sem.name_from, NameFrom::Author);
    assert!(input.sem.flags.contains(SemFlags::EDITABLE));
    assert!(input.sem.flags.contains(SemFlags::FOCUSABLE));
    let text = input.sem.text.as_deref().expect("rare text");
    assert_eq!(text.placeholder.as_deref(), Some("Your name"));
    assert_eq!(text.key_shortcuts.as_deref(), Some("Alt+N"));
    assert_eq!(text.role_description.as_deref(), Some("entry"));
    assert!(input.known.has(Group::Placeholder));
    assert!(input.known.has(Group::KeyShortcuts));
    assert!(input.known.has(Group::RoleDescription));
    assert!(input.known.has(Group::Level));
    assert!(!input.known.has(Group::ValueText));
    assert!(!input.known.has(Group::Live));
    assert_eq!(input.prov.get(Group::Role), Some(ProvCode::ObservedPrimary));
}

#[test]
fn golden_password_records_keep_the_secret_mark_through_fusion() {
    let (e, _st) = replay("password.json");
    e.verify().expect("incremental equals scratch");

    let dialog = e.entry_view(NodeIdx(0)).expect("dialog entry");
    assert_eq!(dialog.sem.role, SemRole::Dialog);
    assert!(dialog.sem.flags.contains(SemFlags::MODAL));

    let password = e.entry_view(NodeIdx(1)).expect("password entry");
    assert_eq!(password.sem.role, SemRole::PasswordBox);
    assert!(password.sem.flags.contains(SemFlags::SECRET));
    assert!(password.sem.flags.contains(SemFlags::EDITABLE));
    assert_eq!(password.name.as_deref(), Some("Password"));
    assert_eq!(password.sem.avail, Avail::Enabled);

    let button = e.entry_view(NodeIdx(2)).expect("button entry");
    assert_eq!(button.sem.role, SemRole::Button);
    assert!(!button.sem.flags.contains(SemFlags::SECRET));
    assert_eq!(button.name.as_deref(), Some("Unlock"));
}

#[test]
fn absent_and_unknown_groups_fuse_to_the_same_default_with_different_known_masks() {
    let mut root = NodeUpdate::new(NodeId(1), "window");
    root.children = vec![NodeId(2), NodeId(3)];
    let mut live_off = NodeUpdate::new(NodeId(2), "status");
    live_off.label = Some("S".into());
    live_off.props.live = Some(LiveProps {
        politeness: LivePoliteness::Off,
        atomic: false,
        relevant: LiveRelevant::default(),
        root: false,
    });
    let mut plain = NodeUpdate::new(NodeId(3), "button");
    plain.label = Some("B".into());
    let u = TreeUpdate::new(Some(tree_info(1, 1, true)), vec![root, live_off, plain]);

    let mut st = TreeState::new();
    st.apply(&u, &limits()).expect("apply");
    let (profile, quirks) = accesskit_profile();
    let mut e = Ivm::new(profile, quirks, NoPatches);
    let mut inputs = Vec::new();
    for (idx, id) in [(0u32, 1u64), (1, 2), (2, 3)] {
        e.add_node(NodeIdx(idx), if idx == 0 { None } else { Some(NodeIdx(0)) })
            .expect("node");
        let view = st.node(TreeId(1), NodeId(id)).expect("view");
        let rec = normalise(&view);
        inputs.push(Input::Life {
            node: NodeIdx(idx),
            src: P0,
            seq: 1,
            alive: true,
        });
        for w in writes_of(&rec) {
            inputs.push(Input::Obs {
                node: NodeIdx(idx),
                src: P0,
                seq: 1,
                write: w,
            });
        }
    }
    e.set_children(NodeIdx(0), &[NodeIdx(1), NodeIdx(2)])
        .expect("children");
    e.apply(inputs);
    e.run(Budget::UNLIMITED);
    e.verify().expect("verify");

    let off = e.entry_view(NodeIdx(1)).expect("live off");
    assert!(off.known.has(Group::Live));
    assert_eq!(off.sem.live, None);
    assert!(off.sem.flags.contains(SemFlags::LIVE_OFF));
    let plain = e.entry_view(NodeIdx(2)).expect("plain");
    assert!(!plain.known.has(Group::Live));
    assert_eq!(plain.sem.live, None);
    assert!(!plain.sem.flags.contains(SemFlags::LIVE_OFF));
}

#[test]
fn unknown_contract_role_keeps_role_unknown_with_raw_hash_and_note() {
    let mut n = NodeUpdate::new(NodeId(1), "mystery_widget");
    n.label = Some("Mystery".into());
    let u = TreeUpdate::new(Some(tree_info(1, 1, true)), vec![n]);
    let mut st = TreeState::new();
    st.apply(&u, &limits()).expect("apply");
    let view = st.node(TreeId(1), NodeId(1)).expect("view");
    let rec = normalise(&view);
    assert_eq!(rec.sem.role, SemRole::Unknown);
    assert_eq!(rec.raw_role, raw_role_hash("mystery_widget"));
    assert!(
        rec.notes
            .contains(gorca_model::sem::Notes::UNMAPPED_ENGINE_ROLE)
    );
    assert!(rec.known.has(Group::Role));

    let (profile, quirks) = accesskit_profile();
    let mut e = Ivm::new(profile, quirks, NoPatches);
    e.add_node(NodeIdx(0), None).expect("node");
    let mut inputs = vec![Input::Life {
        node: NodeIdx(0),
        src: P0,
        seq: 1,
        alive: true,
    }];
    for w in writes_of(&rec) {
        inputs.push(Input::Obs {
            node: NodeIdx(0),
            src: P0,
            seq: 1,
            write: w,
        });
    }
    e.apply(inputs);
    e.run(Budget::UNLIMITED);
    let entry = e.entry_view(NodeIdx(0)).expect("entry");
    assert_eq!(entry.sem.role, SemRole::Unknown);
    assert_eq!(entry.name.as_deref(), Some("Mystery"));
}
