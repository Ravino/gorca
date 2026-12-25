// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin port: PF-2, PF-4, PF-7, strata by tier, the wait governor and the displaced-job
//! rule (a busy plugin's newest job is never skipped).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::field_reassign_with_default
)]

use std::sync::{Arc, Mutex};

use super::*;
use crate::hints::NavHint;
use gorca_model::{SrcNodeId, SynthRole};

#[derive(Default)]
struct Shared {
    jobs: Vec<(bool, Job)>,
    replies: Vec<Reply>,
    waits: Vec<bool>,
    cancel_calls: u32,
}

struct Fake {
    metas: Vec<PluginMeta>,
    sh: Arc<Mutex<Shared>>,
    inputs: Vec<Vec<InputDecl>>,
    vact_decls: Vec<Vec<VActionDecl>>,
    vact_selectors: Vec<Vec<gorca_model::VSelector>>,
    vgroup_decls: Vec<Vec<VGroupDecl>>,
    vgroup_selectors: Vec<Vec<gorca_model::VSelector>>,
}

impl ScopeRunner for Fake {
    fn plugins(&self) -> &[PluginMeta] {
        &self.metas
    }
    fn inputs(&self) -> Vec<Vec<InputDecl>> {
        self.inputs.clone()
    }
    fn vaction_decls(&self) -> Vec<Vec<VActionDecl>> {
        self.vact_decls.clone()
    }
    fn vaction_selectors(&self) -> Vec<Vec<gorca_model::VSelector>> {
        self.vact_selectors.clone()
    }
    fn vgroup_decls(&self) -> Vec<Vec<VGroupDecl>> {
        self.vgroup_decls.clone()
    }
    fn vgroup_matches(&self, row: &Row) -> Vec<(usize, usize)> {
        if row
            .class
            .as_deref()
            .is_some_and(|c| c.split_whitespace().any(|x| x == "layout"))
        {
            self.vgroup_decls
                .iter()
                .enumerate()
                .flat_map(|(p, ds)| (0..ds.len()).map(move |i| (p, i)))
                .collect()
        } else {
            Vec::new()
        }
    }
    fn vgroup_selectors(&self) -> Vec<Vec<gorca_model::VSelector>> {
        self.vgroup_selectors.clone()
    }
    fn vaction_matches(&self, row: &Row) -> Vec<(usize, usize)> {
        if row
            .class
            .as_deref()
            .is_some_and(|c| c.split_whitespace().any(|x| x == "watch"))
        {
            let mut out = Vec::new();
            for (p, decls) in self.vact_decls.iter().enumerate() {
                for di in 0..decls.len() {
                    out.push((p, di));
                }
            }
            out
        } else {
            Vec::new()
        }
    }
    fn watches(&self, row: &Row) -> Vec<(usize, u16)> {
        // Every plugin watches nodes with class token `watch`.
        if row
            .class
            .as_deref()
            .is_some_and(|c| c.split_whitespace().any(|x| x == "watch"))
        {
            (0..self.metas.len()).map(|p| (p, 1)).collect()
        } else {
            Vec::new()
        }
    }
    fn interactive(&mut self, _t0: u64, wait: bool, jobs: Vec<Job>) -> Handoff {
        let mut s = self.sh.lock().unwrap();
        s.waits.push(wait);
        let n = jobs.len() as u32;
        s.jobs.extend(jobs.into_iter().map(|j| (true, j)));
        Handoff {
            asked: n,
            ..Handoff::default()
        }
    }
    fn background(&mut self, jobs: Vec<Job>) {
        self.sh
            .lock()
            .unwrap()
            .jobs
            .extend(jobs.into_iter().map(|j| (false, j)));
    }
    fn poll(&mut self, out: &mut Vec<Reply>) {
        out.append(&mut self.sh.lock().unwrap().replies);
    }
    fn outstanding(&self) -> bool {
        false
    }
    fn cancel_third_parties(&mut self) {
        self.sh.lock().unwrap().cancel_calls += 1;
    }
}

struct Flat {
    kids: HashMap<u32, Vec<u32>>,
}

impl Tree for Flat {
    fn parent(&self, n: u32) -> Option<u32> {
        self.kids
            .iter()
            .find(|(_, c)| c.contains(&n))
            .map(|(p, _)| *p)
    }
    fn children(&self, n: u32) -> Vec<u32> {
        self.kids.get(&n).cloned().unwrap_or_default()
    }
}

fn row(name: &str, class: &str) -> Row {
    Row {
        role: SemRole::Button.code(),
        name: Some(Arc::from(name)),
        class: (!class.is_empty()).then(|| Arc::from(class)),
        ..Row::default()
    }
}

fn bridge(tiers: &[PluginTier]) -> (PluginBridge, Arc<Mutex<Shared>>) {
    let sh = Arc::new(Mutex::new(Shared::default()));
    let metas = tiers
        .iter()
        .enumerate()
        .map(|(i, t)| PluginMeta {
            name: Arc::from(format!("p{i}")),
            tier: *t,
        })
        .collect();
    let runner = Fake {
        metas,
        sh: Arc::clone(&sh),
        inputs: Vec::new(),
        vact_decls: Vec::new(),
        vact_selectors: Vec::new(),
        vgroup_decls: Vec::new(),
        vgroup_selectors: Vec::new(),
    };
    (
        PluginBridge::new(
            Box::new(runner),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        ),
        sh,
    )
}

fn tree() -> Flat {
    let mut kids = HashMap::new();
    kids.insert(0, vec![1, 2]);
    kids.insert(1, vec![3]);
    Flat { kids }
}

fn name_effect(node: u32, text: &str, patch: bool) -> FactEffect {
    FactEffect {
        node,
        group: Group::Name.group_code().0,
        value: Some(FactValue::Text(Arc::from(text))),
        patch,
    }
}

fn done(plugin: usize, t: u64, target: u32, effects: Vec<FactEffect>, reads: Vec<u32>) -> Reply {
    Reply {
        plugin,
        t,
        targets: vec![target],
        body: ReplyBody::Done {
            effects,
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads,
            overflow: false,
            exec_us: 0,
        },
    }
}

fn done_hides(
    plugin: usize,
    t: u64,
    target: u32,
    hides: Vec<HideEffect>,
    reads: Vec<u32>,
) -> Reply {
    Reply {
        plugin,
        t,
        targets: vec![target],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides,
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads,
            overflow: false,
            exec_us: 0,
        },
    }
}

fn done_ext(
    plugin: usize,
    t: u64,
    target: u32,
    effects: Vec<FactEffect>,
    extents: Vec<ExtentEffect>,
    reads: Vec<u32>,
) -> Reply {
    Reply {
        plugin,
        t,
        targets: vec![target],
        body: ReplyBody::Done {
            effects,
            hides: Vec::new(),
            hides_unsupported: 0,
            extents,
            vacts: Vec::new(),
            groups: Vec::new(),
            reads,
            overflow: false,
            exec_us: 0,
        },
    }
}

fn populate(b: &mut PluginBridge) {
    b.upsert(0, row("root", ""));
    b.upsert(1, row("chat", "watch"));
    b.upsert(2, row("other", ""));
    b.upsert(3, row("child text", ""));
}

#[test]
fn a_watched_row_is_derived_in_the_background_and_a_first_party_patch_is_s1() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    assert_eq!(b.pending_len(), 1, "only the watched node is dirty");
    b.background(&tree());
    let (interactive, job) = sh.lock().unwrap().jobs[0].clone();
    assert!(!interactive);
    assert_eq!(job.nodes.len(), 1);
    assert_eq!(job.nodes[0].node, 1);
    assert_eq!(job.nodes[0].cause, cause::ATTACH);
    // The snapshot holds the target, its ancestors and its subtree.
    for n in [0, 1, 3] {
        assert!(job.rows.rows.contains_key(&n), "node {n}");
    }
    sh.lock().unwrap().replies.push(done(
        0,
        job.t,
        1,
        vec![name_effect(1, "Alice, 1 unread", true)],
        vec![1, 3],
    ));
    assert!(b.drain());
    let ops = b.take_ops();
    assert!(matches!(
        ops.as_slice(),
        [FactOp::Patch {
            node: 1,
            taint: TrustTier::T0Core,
            ..
        }]
    ));
    assert_eq!(b.live_len(), 1);
    // PF-4: admitting a fact enqueued nothing.
    assert_eq!(b.pending_len(), 0);
    b.background(&tree());
    assert_eq!(
        sh.lock().unwrap().jobs.len(),
        1,
        "no job followed the admission"
    );
}

#[test]
fn strata_follow_the_tier() {
    for (tier, patch, want) in [
        (PluginTier::FirstParty, true, "patch"),
        (PluginTier::TrustedThirdParty, true, "patch-tainted"),
        (PluginTier::Untrusted, true, "inferred"),
        (PluginTier::FirstParty, false, "inferred"),
    ] {
        let (mut b, sh) = bridge(&[tier]);
        populate(&mut b);
        b.background(&tree());
        let t = sh.lock().unwrap().jobs[0].1.t;
        sh.lock()
            .unwrap()
            .replies
            .push(done(0, t, 1, vec![name_effect(1, "x", patch)], vec![1]));
        b.drain();
        let got = match b.take_ops().as_slice() {
            [
                FactOp::Patch {
                    taint: TrustTier::T0Core,
                    ..
                },
            ] => "patch",
            [
                FactOp::Patch {
                    taint: TrustTier::T3Untrusted,
                    ..
                },
            ] => "patch-tainted",
            [FactOp::Inferred { .. }] => "inferred",
            other => panic!("{other:?}"),
        };
        assert_eq!(got, want, "{tier:?} patch={patch}");
    }
}

#[test]
fn a_reply_for_a_view_that_changed_is_dropped_and_rederived() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.begin_turn();
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    // The child text changes after the snapshot turn.
    b.begin_turn();
    b.upsert(3, row("new text", ""));
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, t, 1, vec![name_effect(1, "old", true)], vec![1, 3]));
    b.drain();
    assert!(
        b.take_ops().is_empty(),
        "a stale reply admits nothing (PF-7)"
    );
    assert_eq!(b.stats().stale_dropped, 1);
    assert_eq!(b.pending_len(), 1, "the target is re-derived");
}

#[test]
fn a_change_of_a_read_node_retracts_and_rederives_only_that_target() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, t, 1, vec![name_effect(1, "v1", true)], vec![1, 3]));
    b.drain();
    b.take_ops();
    // An unrelated node changes: nothing happens (PF-4).
    b.begin_turn();
    b.upsert(2, row("other changed", ""));
    assert_eq!(b.pending_len(), 0);
    assert!(b.take_ops().is_empty());
    // A node the call read changes: the fact is retracted, the target is dirty.
    b.begin_turn();
    b.upsert(3, row("child text 2", ""));
    assert_eq!(b.pending_len(), 1);
    assert!(matches!(
        b.take_ops().as_slice(),
        [FactOp::Retract {
            node: 1,
            patch: true,
            ..
        }]
    ));
    assert_eq!(b.live_len(), 0);
    // An identical row is not a change.
    b.begin_turn();
    assert!(!b.upsert(3, row("child text 2", "")));
}

#[test]
fn a_plugin_sees_only_observed_rows_never_another_plugins_patch() {
    // PF-2: plugin 0's patch is applied to the engine, never to the rows the snapshot copies.
    let (mut b, sh) = bridge(&[PluginTier::FirstParty, PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done(
        0,
        t,
        1,
        vec![name_effect(1, "patched by p0", true)],
        vec![1],
    ));
    b.drain();
    assert!(!b.take_ops().is_empty());
    b.begin_turn();
    b.upsert(3, row("child changed", ""));
    b.background(&tree());
    let s = sh.lock().unwrap();
    let last = &s.jobs.last().unwrap().1;
    let seen = last.rows.rows.get(&1).unwrap().row.name.as_deref();
    assert_eq!(seen, Some("chat"), "the observed name, not the patch");
}

#[test]
fn secret_nodes_are_absent_from_snapshots() {
    let (mut b, sh) = bridge(&[PluginTier::Untrusted]);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("chat", "watch"));
    let mut pw = row("pw", "");
    pw.secret = true;
    b.upsert(3, pw);
    b.background(&tree());
    let s = sh.lock().unwrap();
    assert!(!s.jobs[0].1.rows.rows.contains_key(&3));
}

#[test]
fn focus_derives_only_nodes_without_a_live_fact_and_waits_once_per_path() {
    let gov = Arc::new(Governor::default());
    let sh = Arc::new(Mutex::new(Shared::default()));
    let mk = |sh: &Arc<Mutex<Shared>>| {
        PluginBridge::new(
            Box::new(Fake {
                metas: vec![PluginMeta {
                    name: Arc::from("p0"),
                    tier: PluginTier::FirstParty,
                }],
                sh: Arc::clone(sh),
                inputs: Vec::new(),
                vact_decls: Vec::new(),
                vact_selectors: Vec::new(),
                vgroup_decls: Vec::new(),
                vgroup_selectors: Vec::new(),
            }),
            Arc::clone(&gov),
            ScopeSpec::default(),
        )
    };
    // Two writers of one keypress path (an app actor and a document actor).
    let mut app = mk(&sh);
    let mut doc = mk(&sh);
    for b in [&mut app, &mut doc] {
        populate(b);
    }
    let t0 = 10_000_000;
    app.interactive(&[1, 0], &tree(), t0);
    doc.interactive(&[1, 0], &tree(), t0 + 50_000);
    assert_eq!(
        sh.lock().unwrap().waits,
        vec![true, false],
        "one wait per path"
    );
    // A later keypress, outside the window, waits again (once the writer's own limit passed).
    app.begin_turn();
    app.upsert(3, row("changed", ""));
    app.interactive(&[1], &tree(), t0 + 100_000_000);
    assert_eq!(sh.lock().unwrap().waits.last(), Some(&true));
    // A flapping focus: the same writer asks again 1 ms later and does not wait.
    let (mut b, sh2) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.interactive(&[1], &tree(), 50_000_000);
    b.begin_turn();
    b.upsert(3, row("changed", ""));
    b.interactive(&[1], &tree(), 51_000_000);
    assert_eq!(sh2.lock().unwrap().waits, vec![true, false]);
}

#[test]
fn a_displaced_or_skipped_job_is_requeued_not_lost() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.interactive(&[1], &tree(), 1_000_000);
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t,
        targets: vec![1],
        body: ReplyBody::Failed {
            requeue: true,
            fault: false,
        },
    });
    b.drain();
    assert_eq!(b.pending_len(), 1, "the displaced job's node runs next");
    assert_eq!(b.stats().requeued, 1);
    b.background(&tree());
    assert_eq!(sh.lock().unwrap().jobs.len(), 2);
}

#[test]
fn masking_removes_the_plugins_facts_and_unmasking_rederives() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, t, 1, vec![name_effect(1, "x", true)], vec![1]));
    b.drain();
    b.take_ops();
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: 0,
        targets: vec![],
        body: ReplyBody::Masked,
    });
    b.drain();
    assert!(matches!(
        b.take_ops().as_slice(),
        [FactOp::Retract { .. }, FactOp::Mask { plugin: 0 }]
    ));
    assert_eq!(b.live_len(), 0);
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: 0,
        targets: vec![],
        body: ReplyBody::Unmasked,
    });
    b.drain();
    assert_eq!(b.pending_len(), 1);
}

#[test]
fn computed_ops_reach_the_engine_and_leave_with_the_mask() {
    use crate::fact_runtime::{FactEngine, FactNodeIndex, WriterLookup, app_scope};
    use gorca_fact_api::{SliceBudget, WriterKey};
    use gorca_fuse::{Budget, Input, NoPatches, NoQuirks, PrimarySlot, Profile, Rules};
    use gorca_model::fact::SourceId;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};

    struct OneNode {
        key: NodeKey,
    }
    impl FactNodeIndex for OneNode {
        fn key_of(&self, idx: NodeIdx) -> Option<NodeKey> {
            (idx == NodeIdx(1)).then_some(self.key)
        }
        fn idx_of(&self, key: NodeKey) -> Option<NodeIdx> {
            (key == self.key).then_some(NodeIdx(1))
        }
    }

    let app = AppId {
        connector: ConnectorId(1),
        serial: 1,
    };
    let key = NodeKey {
        app,
        local: LocalId(1),
    };
    let idx = OneNode { key };
    let scope = app_scope(app);
    let engine = FactEngine::with_virtual_clock(0);
    let mut ivm = Ivm::new(
        Profile::new(&[PrimarySlot::P0], Rules::aria()),
        NoQuirks,
        NoPatches,
    );
    ivm.add_node(NodeIdx(1), None).unwrap();
    ivm.apply([
        Input::Life {
            node: NodeIdx(1),
            src: PrimarySlot::P0,
            seq: 1,
            alive: true,
        },
        Input::Obs {
            node: NodeIdx(1),
            src: PrimarySlot::P0,
            seq: 1,
            write: Write::Val(Val::Name(Arc::from("observed"))),
        },
    ]);
    ivm.run(Budget::UNLIMITED);
    let metas = vec![
        PluginMeta {
            name: Arc::from("fp"),
            tier: PluginTier::FirstParty,
        },
        PluginMeta {
            name: Arc::from("tp"),
            tier: PluginTier::Untrusted,
        },
    ];
    let specs = default_fact_sources(&metas, engine.grant_policy());
    let mut src = PluginSources::register(&engine, scope, &metas, specs);
    let writer = WriterKey::of(scope);
    let now = engine.now_ms();
    let events = engine.take_events(writer);
    let _ = engine.apply_events(&mut ivm, &events, &idx, now);
    let name = |ivm: &Ivm<NoQuirks, NoPatches>| {
        ivm.entry_view(NodeIdx(1))
            .unwrap()
            .name
            .as_deref()
            .map(str::to_owned)
    };
    src.apply(
        &mut ivm,
        &idx,
        vec![FactOp::Patch {
            node: 1,
            plugin: Arc::from("fp"),
            write: Write::Val(Val::Name(Arc::from("patched"))),
            taint: TrustTier::T0Core,
        }],
    );
    ivm.run(Budget::UNLIMITED);
    assert_eq!(name(&ivm).as_deref(), Some("patched"));
    src.apply(&mut ivm, &idx, vec![FactOp::Mask { plugin: 0 }]);
    let events = engine.take_events(writer);
    let _ = engine.apply_events(&mut ivm, &events, &idx, engine.now_ms());
    ivm.run(Budget::UNLIMITED);
    assert_eq!(name(&ivm).as_deref(), Some("observed"));
    // An S4 fact goes through the runtime port/admission slice and never overrides an observed
    // name (it only fills), while its source stays registered in the writer.
    src.apply(
        &mut ivm,
        &idx,
        vec![FactOp::Inferred {
            node: 1,
            plugin: 1,
            write: Write::Val(Val::Name(Arc::from("inferred"))),
        }],
    );
    {
        let lookup = WriterLookup::new(&ivm, &idx, scope);
        let _ = engine.pump(writer, &lookup, SliceBudget::default());
    }
    let events = engine.take_events(writer);
    let _ = engine.apply_events(&mut ivm, &events, &idx, engine.now_ms());
    ivm.run(Budget::UNLIMITED);
    assert_eq!(name(&ivm).as_deref(), Some("observed"));
    assert!(
        ivm.side()
            .source_name(SourceId {
                slot: 0x8001,
                generation: 0
            })
            .is_some()
    );
    src.release();
}

#[test]
fn plugin_check_fact_reaches_the_fused_state_and_speaks_checked() {
    use gorca_fact_api::WriterKey;
    use gorca_fuse::{Budget, Input, Ivm, NoPatches, NoQuirks, PrimarySlot, Profile, Rules};
    use gorca_model::sem::{Check, SemRole};

    use crate::fact_runtime::app_scope;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};

    struct OneNode {
        key: NodeKey,
    }
    impl FactNodeIndex for OneNode {
        fn key_of(&self, idx: NodeIdx) -> Option<NodeKey> {
            (idx == NodeIdx(1)).then_some(self.key)
        }
        fn idx_of(&self, key: NodeKey) -> Option<NodeIdx> {
            (key == self.key).then_some(NodeIdx(1))
        }
    }

    let app = AppId {
        connector: ConnectorId(1),
        serial: 1,
    };
    let key = NodeKey {
        app,
        local: LocalId(1),
    };
    let idx = OneNode { key };
    let scope = app_scope(app);
    let engine = FactEngine::with_virtual_clock(0);
    let mut ivm = Ivm::new(
        Profile::new(&[PrimarySlot::P0], Rules::aria()),
        NoQuirks,
        NoPatches,
    );
    ivm.add_node(NodeIdx(1), None).unwrap();
    ivm.apply([
        Input::Life {
            node: NodeIdx(1),
            src: PrimarySlot::P0,
            seq: 1,
            alive: true,
        },
        Input::Obs {
            node: NodeIdx(1),
            src: PrimarySlot::P0,
            seq: 1,
            write: Write::Val(Val::Role(SemRole::Checkbox)),
        },
        Input::Obs {
            node: NodeIdx(1),
            src: PrimarySlot::P0,
            seq: 2,
            write: Write::Val(Val::Check(Check::Off)),
        },
    ]);
    ivm.run(Budget::UNLIMITED);
    let metas = vec![PluginMeta {
        name: Arc::from("fp"),
        tier: PluginTier::FirstParty,
    }];
    let specs = default_fact_sources(&metas, engine.grant_policy());
    let mut src = PluginSources::register(&engine, scope, &metas, specs);
    let writer = WriterKey::of(scope);
    let now = engine.now_ms();
    let events = engine.take_events(writer);
    let _ = engine.apply_events(&mut ivm, &events, &idx, now);
    // A plugin's `GROUP_CHECK` fact (code 2: On) goes through the same `to_write` mapping and
    // fuses into the checkbox: the presentation says "checked", not "not checked".
    src.apply(
        &mut ivm,
        &idx,
        vec![FactOp::Patch {
            node: 1,
            plugin: Arc::from("fp"),
            write: to_write(Group::Check, &FactValue::Code(2)).unwrap(),
            taint: TrustTier::T0Core,
        }],
    );
    ivm.run(Budget::UNLIMITED);
    let entry = ivm.entry_view(NodeIdx(1)).expect("fused entry");
    assert_eq!(entry.sem.role, SemRole::Checkbox);
    assert_eq!(entry.sem.check, Check::On);
    let fields = gorca_present::browse::marker_fields(&entry, false);
    assert!(
        fields.iter().any(|f| {
            f.content == gorca_present::Content::word(gorca_i18n::MsgId::StateChecked)
        }),
        "checked speech: {fields:?}"
    );
    src.release();
}

#[test]
fn identity_is_the_executable_and_only_that_is_verified() {
    let name: Arc<str> = Arc::from("web.telegram.org");
    // A self-reported name is never evidence.
    let (app, verified) = scope_identity(&name, None);
    assert_eq!((&*app, verified), ("web.telegram.org", false));
    let (app, verified) = scope_identity(&name, Some(&Arc::from("")));
    assert!(!verified && &*app == "web.telegram.org");
    // With the executable from the bus credentials the identity is the executable.
    let (app, verified) = scope_identity(&name, Some(&Arc::from("firefox-esr")));
    assert_eq!((&*app, verified), ("firefox-esr", true));
    let (app, verified) = scope_identity(&name, Some(&Arc::from("flatpak:org.mozilla.firefox")));
    // A flatpak id names the application for first-party plugins but is never verified.
    assert_eq!((&*app, verified), ("flatpak:org.mozilla.firefox", false));
    let (app, verified) = scope_identity(&name, Some(&Arc::from("snap:chromium")));
    assert_eq!((&*app, verified), ("snap:chromium", true));
}

#[test]
fn a_secret_node_is_never_watched_derived_or_given_a_fact() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    b.upsert(0, row("root", ""));
    // A password field with a class the plugin watches: no watch, no job, however often it changes.
    let mut pw = row("Password", "watch");
    pw.secret = true;
    b.upsert(1, pw.clone());
    b.begin_turn();
    pw.text = Some(Arc::from("abc"));
    b.upsert(1, pw);
    assert_eq!(b.pending_len(), 0, "a secret node is not dirty");
    b.interactive(&[1], &tree(), 1_000_000);
    b.background(&tree());
    assert!(
        sh.lock().unwrap().jobs.is_empty(),
        "no job for a secret focus"
    );

    // A node that becomes secret after it was derived loses its fact and its token.
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, t, 1, vec![name_effect(1, "v", true)], vec![1]));
    b.drain();
    b.take_ops();
    assert_eq!(b.live_len(), 1);
    b.begin_turn();
    let mut now_secret = row("chat", "watch");
    now_secret.secret = true;
    b.upsert(1, now_secret);
    assert_eq!(b.live_len(), 0);
    assert!(matches!(
        b.take_ops().as_slice(),
        [FactOp::Retract {
            node: 1,
            patch: true,
            ..
        }]
    ));

    // A reply naming a secret node is dropped whole.
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    let mut pw = row("pw", "");
    pw.secret = true;
    b.upsert(3, pw);
    // The call read node 3 before it turned secret; its fact about 3 must not be admitted.
    sh.lock().unwrap().replies.push(done(
        0,
        t + 1,
        1,
        vec![name_effect(3, "leak", true), name_effect(1, "ok", true)],
        vec![1, 3],
    ));
    b.drain();
    let ops = b.take_ops();
    assert!(
        ops.iter()
            .all(|o| !matches!(o, FactOp::Patch { node: 3, .. })),
        "{ops:?}"
    );
    assert_eq!(b.stats().secret_dropped, 1);
}

#[test]
fn mask_secret_drops_a_sent_row_and_retracts_what_a_plugin_derived_from_it() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.begin_turn();
    let mut chat = row("chat", "watch");
    chat.text = Some(Arc::from("modal-canary"));
    b.upsert(1, chat);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done(
        0,
        t,
        1,
        vec![name_effect(1, "derived", true)],
        vec![1],
    ));
    b.drain();
    assert_eq!(b.take_ops().len(), 1);
    assert_eq!(b.live_len(), 1);
    b.begin_turn();
    assert!(b.mask_secret(1));
    assert!(!b.mask_secret(1), "masking is idempotent");
    assert_eq!(b.live_len(), 0, "facts derived from the row are dropped");
    assert!(matches!(
        b.take_ops().as_slice(),
        [FactOp::Retract {
            node: 1,
            patch: true,
            ..
        }]
    ));
    assert!(
        b.snapshot(&[1], &tree(), false).rows.is_empty(),
        "a masked node is absent from every plugin read"
    );
}

#[test]
fn masking_retracts_the_facts_so_an_unmask_cannot_bring_back_stale_ones() {
    let (mut b, sh) = bridge(&[PluginTier::Untrusted]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, t, 1, vec![name_effect(1, "s4", false)], vec![1]));
    b.drain();
    assert_eq!(b.take_ops().len(), 1);
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: 0,
        targets: vec![],
        body: ReplyBody::Masked,
    });
    b.drain();
    let ops = b.take_ops();
    assert!(
        matches!(
            ops.as_slice(),
            [
                FactOp::Retract {
                    node: 1,
                    patch: false,
                    ..
                },
                FactOp::Mask { .. }
            ]
        ),
        "{ops:?}"
    );
}

/// The WIT `states` contract (`host.states`, `view-node.states`): the `flags` group in bits 0..31
/// as the registry numbers them, the structural bits of the source's states from bit 32.
#[test]
fn the_state_bits_of_a_row_have_the_layout_the_wit_documents() {
    use gorca_model::StructFlags;
    use gorca_model::sem::SemFlags;
    assert_eq!(state_bits(SemFlags::empty(), StructFlags::empty()), 0);
    assert_eq!(state_bits(SemFlags::REQUIRED, StructFlags::empty()), 1);
    assert_eq!(
        state_bits(SemFlags::FOCUSABLE, StructFlags::empty()),
        1 << 7
    );
    assert_eq!(state_bits(SemFlags::SECRET, StructFlags::empty()), 1 << 21);
    for (f, bit) in [
        (StructFlags::SHOWING, 32),
        (StructFlags::VISIBLE, 33),
        (StructFlags::DEFUNCT, 34),
        (StructFlags::FOCUSABLE, 35),
        (StructFlags::FOCUSED, 36),
        (StructFlags::MULTILINE, 37),
        (StructFlags::ACTIVE, 38),
    ] {
        assert_eq!(state_bits(SemFlags::empty(), f), 1u64 << bit, "{f:?}");
    }
    assert_eq!(
        state_bits(SemFlags::SECRET | SemFlags::BUSY, StructFlags::SHOWING),
        (1 << 21) | (1 << 2) | (1 << 32)
    );
    // The flags group never reaches the structural half.
    assert_eq!(state_bits(SemFlags::all(), StructFlags::empty()) >> 32, 0);
}

#[test]
fn a_role_fact_never_turns_an_interactive_node_into_one_that_is_not_operable() {
    use gorca_model::sem::SemRole;
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    // The watched node is a link by its source; node 3 is plain.
    let mut link = row("chat", "watch");
    link.role = SemRole::Link.code();
    b.upsert(1, link);
    let mut plain = row("child text", "");
    plain.role = SemRole::Generic.code();
    b.upsert(3, plain);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    let role = |node: u32, r: SemRole| FactEffect {
        node,
        group: Group::Role.group_code().0,
        value: Some(FactValue::Code(r.code())),
        patch: true,
    };
    sh.lock().unwrap().replies.push(done(
        0,
        job.t,
        1,
        vec![
            role(1, SemRole::ListItem), // refused: a link stays operable
            role(3, SemRole::Heading),  // a plain node may become a heading
        ],
        vec![1, 3],
    ));
    assert!(b.drain());
    let ops = b.take_ops();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert!(matches!(ops[0], FactOp::Patch { node: 3, .. }));
    // A refinement between interactive roles is allowed.
    assert_eq!(b.stats().downgrade_refused, 1);
}

// ---- input policy rows (ADR-0032) ------------------------------------------------------------

fn set_of(owner: &str, id: u8) -> Arc<gorca_model::PassSet> {
    Arc::new(gorca_model::PassSet {
        owner: Arc::from(owner),
        id,
        chords: Arc::from(vec![Arc::from("up")]),
    })
}

fn decl_watch(items: gorca_model::ItemFocus, pass: Option<Arc<gorca_model::PassSet>>) -> InputDecl {
    InputDecl {
        on: InputOn::Watch(1),
        items,
        pass,
    }
}

fn decl_page(items: gorca_model::ItemFocus) -> InputDecl {
    InputDecl {
        on: InputOn::Page,
        items,
        pass: None,
    }
}

fn bridge_with_inputs(
    tiers: &[PluginTier],
    inputs: Vec<Vec<InputDecl>>,
) -> (PluginBridge, Arc<Mutex<Shared>>) {
    let sh = Arc::new(Mutex::new(Shared::default()));
    let metas = tiers
        .iter()
        .enumerate()
        .map(|(i, t)| PluginMeta {
            name: Arc::from(format!("p{i}")),
            tier: *t,
        })
        .collect();
    let runner = Fake {
        metas,
        sh: Arc::clone(&sh),
        inputs,
        vact_decls: Vec::new(),
        vact_selectors: Vec::new(),
        vgroup_decls: Vec::new(),
        vgroup_selectors: Vec::new(),
    };
    (
        PluginBridge::new(
            Box::new(runner),
            Arc::new(Governor::default()),
            ScopeSpec::default(),
        ),
        sh,
    )
}

#[test]
fn a_watched_node_and_the_page_root_get_the_policy_their_rows_declare_and_it_follows_the_row() {
    use gorca_model::ItemFocus::{Browse, Core};
    let (mut b, _sh) = bridge_with_inputs(
        &[PluginTier::Untrusted],
        vec![vec![decl_watch(Browse, None), decl_page(Core)]],
    );
    b.set_root(0);
    populate(&mut b);
    assert!(b.has_policies());
    assert_eq!(
        b.policy_of(1).map(|p| p.items),
        Some(Browse),
        "watched node"
    );
    assert_eq!(b.policy_of(0).map(|p| p.items), Some(Core), "page root");
    assert_eq!(b.policy_of(2), None, "an unwatched node has none");
    let mut dirty = b.take_policy_dirty();
    dirty.sort_unstable();
    assert_eq!(dirty, [0, 1]);
    assert!(b.take_policy_dirty().is_empty(), "taken once");
    // An unrelated change of the root row publishes nothing new.
    b.upsert(0, row("root again", ""));
    assert!(b.take_policy_dirty().is_empty());
    // The row stops matching: the policy is retired and reported.
    b.upsert(1, row("chat", ""));
    assert_eq!(b.policy_of(1), None);
    assert_eq!(b.take_policy_dirty(), [1]);
    // The node leaves the engine: the root's policy goes with it.
    b.remove(0);
    assert_eq!(b.policy_of(0), None);
    assert_eq!(b.take_policy_dirty(), [0]);
}

/// SF-4 / IP-I6: the terminal latch ends third-party input policies too, not only facts and
/// watches; the model is told the affected node changed.
#[test]
fn a_terminal_node_retires_third_party_input_policies() {
    use gorca_model::ItemFocus::Browse;
    let (mut b, _sh) = bridge_with_inputs(
        &[PluginTier::TrustedThirdParty],
        vec![vec![decl_watch(Browse, None)]],
    );
    populate(&mut b);
    assert_eq!(b.policy_of(1).map(|p| p.items), Some(Browse));
    let _ = b.take_policy_dirty();
    let mut term = row("Terminal", "");
    term.role = SemRole::Terminal.code();
    b.upsert(4, term);
    assert_eq!(
        b.policy_of(1),
        None,
        "third-party policy ends at the terminal"
    );
    assert_eq!(b.take_policy_dirty(), [1]);
}

#[test]
fn a_plugin_without_rows_declares_nothing_and_costs_no_dirty_node() {
    let (mut b, _sh) = bridge(&[PluginTier::FirstParty]);
    b.set_root(0);
    populate(&mut b);
    assert!(!b.has_policies());
    assert!(b.take_policy_dirty().is_empty());
}

#[test]
fn a_masked_plugin_loses_its_policy_and_gets_it_back_on_unmask() {
    use gorca_model::ItemFocus::Browse;
    let (mut b, sh) = bridge_with_inputs(
        &[PluginTier::Untrusted],
        vec![vec![decl_watch(Browse, None)]],
    );
    populate(&mut b);
    b.take_policy_dirty();
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: 0,
        targets: vec![],
        body: ReplyBody::Masked,
    });
    b.drain();
    assert_eq!(b.policy_of(1), None, "IP-I6: it vanishes with its source");
    assert_eq!(b.take_policy_dirty(), [1]);
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: 0,
        targets: vec![],
        body: ReplyBody::Unmasked,
    });
    b.drain();
    assert_eq!(b.policy_of(1).map(|p| p.items), Some(Browse));
}

#[test]
fn a_secret_node_and_a_third_party_behind_a_frame_never_get_a_policy() {
    use gorca_model::ItemFocus::Browse;
    let rows = vec![
        vec![decl_watch(Browse, None)],
        vec![decl_watch(Browse, None)],
    ];
    let (mut b, _sh) = bridge_with_inputs(&[PluginTier::FirstParty, PluginTier::Untrusted], rows);
    // A secret node is never watched: AC-1.
    let mut secret = row("pw", "watch");
    secret.secret = true;
    b.upsert(5, secret);
    assert_eq!(b.policy_of(5), None);
    // Behind a frame boundary only the first-party plugin keeps its say (SC-3).
    b.upsert(1, row("chat", "watch"));
    assert!(b.policy_of(1).is_some());
    let mut opaque = FastSet::default();
    opaque.insert(1);
    b.set_opaque(opaque);
    let p = b.policy_of(1).expect("first party remains");
    assert_eq!(p.items, Browse);
    // Both plugins declare the same: drop the first party to prove the third party's is gone.
    let rows = vec![Vec::new(), vec![decl_watch(Browse, None)]];
    let (mut b, _sh) = bridge_with_inputs(&[PluginTier::FirstParty, PluginTier::Untrusted], rows);
    b.upsert(1, row("chat", "watch"));
    assert!(b.policy_of(1).is_some());
    let mut opaque = FastSet::default();
    opaque.insert(1);
    b.set_opaque(opaque);
    assert_eq!(b.policy_of(1), None, "a third party's row ends at a frame");
    b.set_opaque(FastSet::default());
    assert!(b.policy_of(1).is_some(), "and returns when the frame goes");
    // A node that becomes secret loses it.
    let mut pw = row("chat", "watch");
    pw.secret = true;
    b.upsert(1, pw);
    assert_eq!(b.policy_of(1), None);
}

#[test]
fn owners_resolve_first_party_first_and_core_over_browse() {
    use gorca_model::ItemFocus::{Browse, Core};
    let rows = vec![
        vec![decl_watch(Browse, Some(set_of("Third", 1)))],
        vec![decl_watch(Core, Some(set_of("Third two", 2)))],
        vec![decl_watch(Browse, Some(set_of("First", 3)))],
    ];
    let (mut b, _sh) = bridge_with_inputs(
        &[
            PluginTier::TrustedThirdParty,
            PluginTier::TrustedThirdParty,
            PluginTier::FirstParty,
        ],
        rows,
    );
    b.upsert(1, row("chat", "watch"));
    let p = b.policy_of(1).expect("policy");
    assert_eq!(
        p.items, Browse,
        "the first-party rule beats Core of a third party"
    );
    assert_eq!(
        p.pass.as_ref().map(|s| s.id),
        Some(3),
        "its set wins (PK-8)"
    );
}

// ---- ADR-0030 LP-c: extent claims and plugin setpos refusal -------------------------------

#[test]
fn a_first_party_extent_claim_is_built_and_withdrawn() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        vec![ExtentEffect {
            node: 1,
            open_ended: true,
        }],
        vec![1],
    ));
    assert!(b.drain());
    let e = b.extent_of(1).expect("extent published");
    assert!(
        e.open_ended
            .as_ref()
            .is_some_and(|o| &*o.owner == "p0" && !o.tainted)
    );
    assert!(!e.suspect);
    assert_eq!(b.take_extent_dirty(), vec![1]);
    assert_eq!(b.stats().extents, 1);
    assert!(b.has_extents());

    // The next reply omits the claim: it is withdrawn.
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock()
        .unwrap()
        .replies
        .push(done_ext(0, job.t, 1, Vec::new(), Vec::new(), vec![1]));
    assert!(b.drain());
    assert!(b.extent_of(1).is_none());
    assert_eq!(b.take_extent_dirty(), vec![1]);
    assert!(!b.has_extents());
}

#[test]
fn an_untrusted_extent_is_advisory_and_a_trusted_one_is_tainted() {
    let (mut b, sh) = bridge(&[PluginTier::Untrusted]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        vec![ExtentEffect {
            node: 1,
            open_ended: true,
        }],
        vec![1],
    ));
    b.drain();
    assert!(b.extent_of(1).is_none(), "T3 is advisory only");
    assert_eq!(b.stats().extent_advisory, 1);
    assert_eq!(b.stats().extents, 0);

    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        vec![ExtentEffect {
            node: 1,
            open_ended: true,
        }],
        vec![1],
    ));
    b.drain();
    let e = b.extent_of(1).expect("T3-trusted claim is built");
    assert!(e.open_ended.as_ref().is_some_and(|o| o.tainted));
}

#[test]
fn a_first_party_claim_wins_over_a_trusted_third_party_claim() {
    // p0 is T3-trusted, p1 is first-party: the untainted owner wins whatever the plugin id.
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty, PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let jobs = sh.lock().unwrap().jobs.clone();
    assert_eq!(jobs.len(), 2);
    for (_, job) in jobs {
        sh.lock().unwrap().replies.push(done_ext(
            job.plugin,
            job.t,
            1,
            Vec::new(),
            vec![ExtentEffect {
                node: 1,
                open_ended: true,
            }],
            vec![1],
        ));
    }
    b.drain();
    let e = b.extent_of(1).expect("extent published");
    assert_eq!(&*e.open_ended.as_ref().unwrap().owner, "p1");
    assert!(!e.open_ended.as_ref().unwrap().tainted);
    // Withdrawing the first-party claim falls back to the trusted owner, tainted.
    b.background(&tree());
    let (_, job) = sh
        .lock()
        .unwrap()
        .jobs
        .iter()
        .find(|(_, j)| j.plugin == 1)
        .unwrap()
        .clone();
    sh.lock()
        .unwrap()
        .replies
        .push(done_ext(1, job.t, 1, Vec::new(), Vec::new(), vec![1]));
    b.drain();
    let e = b.extent_of(1).expect("fallback claim");
    assert_eq!(&*e.open_ended.as_ref().unwrap().owner, "p0");
    assert!(e.open_ended.as_ref().unwrap().tainted);
}

#[test]
fn the_live_extent_claims_of_one_plugin_are_capped_at_64() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    for n in 4..=65u32 {
        b.upsert(n, row("node", ""));
    }
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    let extents: Vec<ExtentEffect> = (1..=65u32)
        .map(|node| ExtentEffect {
            node,
            open_ended: true,
        })
        .collect();
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        extents,
        (1..=65).collect(),
    ));
    b.drain();
    assert_eq!(b.extent_nodes().len(), MAX_EXTENT_CLAIMS);
    assert_eq!(b.stats().extent_limit, 1);
    assert!(b.extent_of(65).is_none());
}

#[test]
fn a_plugin_setpos_fact_is_refused_visibly_and_counted() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(done(
        0,
        job.t,
        1,
        vec![FactEffect {
            node: 1,
            group: Group::SetPos.group_code().0,
            value: Some(FactValue::Position { index: 2, count: 5 }),
            patch: true,
        }],
        vec![1],
    ));
    assert!(b.drain());
    assert!(b.take_ops().is_empty(), "no fact op for a refused setpos");
    assert_eq!(b.stats().setpos_not_admitted, 1);
    assert_eq!(b.stats().facts, 0);
    assert_eq!(b.stats().unsupported, 0);
}

#[test]
fn a_stale_token_drop_does_not_retire_a_newer_claim_of_the_same_plugin() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.upsert(4, row("four", ""));
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    let t = job.t;
    let extent = vec![ExtentEffect {
        node: 1,
        open_ended: true,
    }];
    // Token T1 on target 1 claims node 1 and read node 3.
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t,
        targets: vec![1],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: extent.clone(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![1, 3],
            overflow: false,
            exec_us: 0,
        },
    });
    // A newer reply on target 2 re-claims node 1 and read node 4.
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t,
        targets: vec![2],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: extent,
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![1, 2, 4],
            overflow: false,
            exec_us: 0,
        },
    });
    assert!(b.drain());
    assert!(b.extent_of(1).is_some());
    // Invalidate T1 through a node only T1 read: its drop must not retire T2's claim.
    b.touch(3);
    assert!(
        b.extent_of(1).is_some(),
        "the newer token's claim on node 1 survives the stale drop"
    );
    assert_eq!(b.live_len(), 1, "only the newer token remains");
    // Dropping the owner retires it.
    b.touch(4);
    assert!(b.extent_of(1).is_none());
}

#[test]
fn an_extent_on_an_unread_node_is_refused() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        vec![ExtentEffect {
            node: 3,
            open_ended: true,
        }],
        vec![1],
    ));
    b.drain();
    assert!(b.extent_of(3).is_none(), "node 3 was not read or targeted");
    assert_eq!(b.stats().extents, 0);
}

#[test]
fn an_explicit_withdrawal_is_counted_apart_from_admissions() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    // Target 2 owns the claim.
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: job.t,
        targets: vec![2],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: vec![ExtentEffect {
                node: 1,
                open_ended: true,
            }],
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![1, 2],
            overflow: false,
            exec_us: 0,
        },
    });
    b.drain();
    assert_eq!(b.stats().extents, 1);
    // Another token of the plugin explicitly withdraws it (`open_ended = false`).
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        vec![ExtentEffect {
            node: 1,
            open_ended: false,
        }],
        vec![1],
    ));
    b.drain();
    assert!(b.extent_of(1).is_none());
    assert_eq!(b.stats().extents, 1, "a withdrawal is not an admission");
    assert_eq!(b.stats().extent_withdrawn, 1);
}

#[test]
fn a_secret_node_gets_no_extent_claim() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    let mut secret = row("secret", "watch");
    secret.secret = true;
    b.upsert(1, secret);
    b.background(&tree());
    let Some((_, job)) = sh.lock().unwrap().jobs.first().cloned() else {
        return;
    };
    sh.lock().unwrap().replies.push(done_ext(
        0,
        job.t,
        1,
        Vec::new(),
        vec![ExtentEffect {
            node: 1,
            open_ended: true,
        }],
        vec![1],
    ));
    b.drain();
    assert!(b.extent_of(1).is_none());
    assert_eq!(b.stats().secret_dropped, 1);
}

fn vact_offer(node: u32, action: VAction) -> VActionEffect {
    VActionEffect::Offer { node, action }
}

fn va(
    id: u16,
    kind: gorca_model::VActKind,
    primary: bool,
    show: gorca_model::ShowAs,
    steps: Vec<gorca_model::VActStep>,
) -> VAction {
    VAction {
        owner: gorca_model::VActOwner {
            id: Arc::from("p0"),
            name: Arc::from("P0"),
            first_party: true,
            tainted: false,
        },
        id,
        label: Arc::from("Reply"),
        kind,
        primary,
        show,
        steps: steps.into(),
        basis: 0,
    }
}

fn done_vacts(plugin: usize, t: u64, target: u32, vacts: Vec<VActionEffect>) -> Reply {
    Reply {
        plugin,
        t,
        targets: vec![target],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts,
            groups: Vec::new(),
            reads: vec![target],
            overflow: false,
            exec_us: 0,
        },
    }
}

#[test]
fn vactions_offer_is_admitted_and_mapped_by_tier() {
    use gorca_model::{VActAim, VActButton, VActKind, VActPointer, VActStep, VActTarget};
    let ptr = VActStep::Pointer(VActPointer {
        target: VActTarget::Host,
        button: VActButton::Left,
        clicks: 1,
        aim: VActAim::Centre,
    });
    let focus = VActStep::Focus(VActTarget::Host);

    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done_vacts(
        0,
        t,
        1,
        vec![vact_offer(
            1,
            va(
                7,
                VActKind::Reply,
                true,
                gorca_model::ShowAs::Button,
                vec![ptr.clone()],
            ),
        )],
    ));
    assert!(b.drain());
    let got = b.vacts_of(1).expect("admitted");
    assert_eq!(got.actions.len(), 1);
    assert!(got.actions[0].primary && got.actions[0].show == gorca_model::ShowAs::Button);
    assert!(b.take_vact_dirty().contains(&1));
    assert_eq!(b.stats().vactions, 1);

    // A third-party pointer click is refused; a focus action with primary+button is degraded.
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done_vacts(
        0,
        t,
        1,
        vec![
            vact_offer(
                1,
                va(
                    7,
                    VActKind::Reply,
                    true,
                    gorca_model::ShowAs::Button,
                    vec![ptr],
                ),
            ),
            vact_offer(
                1,
                va(
                    8,
                    VActKind::OpenMenu,
                    true,
                    gorca_model::ShowAs::Button,
                    vec![focus],
                ),
            ),
        ],
    ));
    assert!(b.drain());
    assert_eq!(b.stats().vact_refused, 1);
    let got = b.vacts_of(1).expect("one admitted");
    assert_eq!(got.actions.len(), 1);
    assert!(!got.actions[0].primary);
    assert_eq!(got.actions[0].show, gorca_model::ShowAs::Attached);
}

/// A bridge whose runner carries manifest declarations and owner-scoped selectors.
fn decl_bridge(
    tiers: &[PluginTier],
    decls: Vec<Vec<VActionDecl>>,
    selectors: Vec<Vec<gorca_model::VSelector>>,
) -> PluginBridge {
    let sh = Arc::new(Mutex::new(Shared::default()));
    let metas = tiers
        .iter()
        .enumerate()
        .map(|(i, t)| PluginMeta {
            name: Arc::from(format!("p{i}")),
            tier: *t,
        })
        .collect();
    PluginBridge::new(
        Box::new(Fake {
            metas,
            sh,
            inputs: Vec::new(),
            vact_decls: decls,
            vact_selectors: selectors,
            vgroup_decls: Vec::new(),
            vgroup_selectors: Vec::new(),
        }),
        Arc::new(Governor::default()),
        ScopeSpec::default(),
    )
}

fn sel(owner: &str, id: u16, class: &str) -> gorca_model::VSelector {
    gorca_model::VSelector {
        owner: Arc::from(owner),
        id,
        tag: None,
        class: Some(Arc::from(class)),
        aria_role: None,
    }
}

fn decl(
    owner: &str,
    id: u16,
    kind: gorca_model::VActKind,
    steps: Vec<gorca_model::VActStep>,
) -> VActionDecl {
    VActionDecl {
        on: VActionOn::Watch(1),
        action: VAction {
            owner: gorca_model::VActOwner {
                id: Arc::from(owner),
                name: Arc::from(owner),
                first_party: true,
                tainted: false,
            },
            id,
            label: Arc::from("Reply"),
            kind,
            primary: false,
            show: gorca_model::ShowAs::Attached,
            steps: steps.into(),
            basis: 0,
        },
    }
}

#[test]
fn virtual_checkable_admission_keeps_one_per_host_and_enforces_tier_and_kind() {
    use gorca_model::{
        ActivateIntent, ShowAs, VActActivate, VActKind, VActStep, VActTarget, VerifyKind,
        VerifySpec,
    };
    let activate = || {
        VActStep::Activate(VActActivate {
            target: VActTarget::Host,
            intent: ActivateIntent::Toggle,
            verify: Some(VerifySpec {
                kind: VerifyKind::State,
                within_ms: 300,
            }),
            web_events: true,
        })
    };
    // First-party: a valid Toggle is admitted, a second checkbox on the same host is refused,
    // and a non-Toggle/Select checkbox kind is refused.
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done_vacts(
        0,
        t,
        1,
        vec![
            vact_offer(
                1,
                va(
                    1,
                    VActKind::Toggle,
                    false,
                    ShowAs::Checkbox,
                    vec![activate()],
                ),
            ),
            vact_offer(
                1,
                va(
                    2,
                    VActKind::Select,
                    false,
                    ShowAs::Checkbox,
                    vec![activate()],
                ),
            ),
            vact_offer(
                1,
                va(
                    3,
                    VActKind::OpenMenu,
                    false,
                    ShowAs::Checkbox,
                    vec![activate()],
                ),
            ),
        ],
    ));
    assert!(b.drain());
    let got = b.vacts_of(1).expect("one checkable admitted");
    assert_eq!(got.actions.len(), 1);
    assert_eq!(got.actions[0].id, 1);
    assert_eq!(got.actions[0].show, ShowAs::Checkbox);
    assert!(matches!(
        &got.actions[0].steps[..],
        [VActStep::Activate(a)]
            if a.target == VActTarget::Host
                && a.intent == ActivateIntent::Toggle
                && a.verify.is_some_and(|v| v.within_ms == 300)
    ));
    assert_eq!(b.stats().vact_refused, 2, "second checkbox + invalid kind");

    // Third-party: checkbox degrades to attached and an activate step is refused outright.
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done_vacts(
        0,
        t,
        1,
        vec![
            vact_offer(
                1,
                va(
                    1,
                    VActKind::Toggle,
                    false,
                    ShowAs::Checkbox,
                    vec![VActStep::Focus(VActTarget::Host)],
                ),
            ),
            vact_offer(
                1,
                va(
                    2,
                    VActKind::Toggle,
                    false,
                    ShowAs::Checkbox,
                    vec![activate()],
                ),
            ),
        ],
    ));
    assert!(b.drain());
    let got = b.vacts_of(1).expect("degraded attached action");
    assert_eq!(got.actions.len(), 1);
    assert_eq!(got.actions[0].show, ShowAs::Attached);
    assert_eq!(b.stats().vact_refused, 1, "T3 activate refused");
}

#[test]
fn vaction_admission_refuses_unknown_invoke_class_and_unowned_selectors() {
    use gorca_model::{
        ActionClass, VActAim, VActAwait, VActButton, VActHover, VActKind, VActPointer, VActStep,
        VActTarget,
    };
    let host = VActTarget::Host;
    let ptr_at = VActStep::Pointer(VActPointer {
        target: host,
        button: VActButton::Left,
        clicks: 1,
        aim: VActAim::At { x: 500, y: 500 },
    });
    let hover_out = VActStep::Hover(VActHover {
        target: host,
        aim: VActAim::Outside(host),
    });
    let press = VActStep::Invoke(host, ActionClass::Press);
    let unknown = VActStep::Invoke(host, ActionClass::Unknown);
    let focus = VActStep::Focus(host);
    let sub_match = VActStep::Cursor(VActTarget::SubMatch(1));
    let await_step = VActStep::Await(VActAwait {
        selector: 1,
        within_ms: 100,
    });

    // `at` and `outside` aims are admitted (ADR-0028 G-2); named invoke classes travel to the
    // source (G-4) and are admitted, while an unknown class fails closed (SF-8).
    let mut b = decl_bridge(
        &[PluginTier::FirstParty],
        vec![vec![
            decl("p0", 1, VActKind::Activate, vec![ptr_at.clone()]),
            decl("p0", 2, VActKind::OpenMenu, vec![hover_out.clone()]),
            decl("p0", 3, VActKind::Activate, vec![unknown]),
            decl("p0", 4, VActKind::Activate, vec![press]),
        ]],
        vec![Vec::new()],
    );
    populate(&mut b);
    let got = b.vacts_of(1).expect("aims and named classes admitted");
    assert_eq!(got.actions.len(), 3);
    assert_eq!(b.stats().vact_refused, 1);

    // An aim toward another owner's selector is refused like any other sub-match target.
    let mut b = decl_bridge(
        &[PluginTier::FirstParty],
        vec![vec![decl(
            "p0",
            1,
            VActKind::Reply,
            vec![VActStep::Pointer(VActPointer {
                target: host,
                button: VActButton::Left,
                clicks: 1,
                aim: VActAim::Outside(VActTarget::SubMatch(1)),
            })],
        )]],
        vec![vec![sel("p1", 1, "item")]],
    );
    populate(&mut b);
    assert!(b.vacts_of(1).is_none(), "foreign selector in aim refused");

    // Selectors are owner-scoped (SF-4): another owner's selector id 1 is not this action's.
    let mut b = decl_bridge(
        &[PluginTier::FirstParty],
        vec![vec![decl(
            "p0",
            1,
            VActKind::OpenMenu,
            vec![sub_match.clone()],
        )]],
        vec![vec![sel("p1", 1, "item")]],
    );
    populate(&mut b);
    assert!(b.vacts_of(1).is_none(), "owner mismatch refused");
    let mut b = decl_bridge(
        &[PluginTier::FirstParty],
        vec![vec![decl("p0", 1, VActKind::OpenMenu, vec![sub_match])]],
        vec![vec![sel("p0", 1, "item")]],
    );
    populate(&mut b);
    assert_eq!(
        b.vacts_of(1).map(|v| v.actions.len()),
        Some(1),
        "matching owner accepted"
    );

    // T3 await-node first is refused; after focus it is accepted.
    let mut b = decl_bridge(
        &[PluginTier::TrustedThirdParty],
        vec![vec![
            decl("p0", 1, VActKind::OpenMenu, vec![await_step.clone()]),
            decl("p0", 2, VActKind::OpenMenu, vec![focus, await_step]),
        ]],
        vec![vec![sel("p0", 1, "item")]],
    );
    populate(&mut b);
    let got = b.vacts_of(1).expect("one admitted");
    assert_eq!(got.actions.len(), 1);
    assert_eq!(got.actions[0].id, 2);
}

#[test]
fn vaction_selectors_resolve_per_owner_on_a_colliding_id() {
    use gorca_model::{VActKind, VActStep, VActTarget};
    let decls = vec![
        vec![decl(
            "p0",
            1,
            VActKind::OpenMenu,
            vec![VActStep::Cursor(VActTarget::SubMatch(1))],
        )],
        vec![decl(
            "p1",
            1,
            VActKind::OpenMenu,
            vec![VActStep::Cursor(VActTarget::SubMatch(1))],
        )],
    ];
    let selectors = vec![vec![sel("p0", 1, "a")], vec![sel("p1", 1, "b")]];
    let mut b = decl_bridge(
        &[PluginTier::FirstParty, PluginTier::FirstParty],
        decls,
        selectors,
    );
    b.upsert(0, row("root", ""));
    b.upsert(1, row("host", "watch"));
    let mut a = row("a", "");
    a.class = Some(Arc::from("a"));
    let mut bb = row("b", "");
    bb.class = Some(Arc::from("b"));
    b.upsert(4, a);
    b.upsert(5, bb);
    let mut kids = HashMap::new();
    kids.insert(0, vec![1]);
    kids.insert(1, vec![4, 5]);
    let tree = Flat { kids };
    let resolved = b
        .vacts_resolved(1, &tree, &|n| Some(u64::from(n)), &|_| true)
        .expect("resolved");
    assert_eq!(resolved.actions.len(), 2);
    let target = |owner: &str| {
        resolved
            .actions
            .iter()
            .find(|a| a.owner.id.as_ref() == owner)
            .and_then(|a| a.steps.first())
            .map(|s| {
                if let VActStep::Cursor(VActTarget::Sub(n)) = s {
                    *n
                } else {
                    0
                }
            })
    };
    assert_eq!(target("p0"), Some(4), "p0 resolves with its own selector");
    assert_eq!(target("p1"), Some(5), "p1 resolves with its own selector");
}

#[test]
fn outside_aim_resolves_its_sub_match_with_the_owner_selector() {
    use gorca_model::{VActAim, VActButton, VActKind, VActPointer, VActStep, VActTarget};
    let decls = vec![vec![decl(
        "p0",
        1,
        VActKind::Reply,
        vec![VActStep::Pointer(VActPointer {
            target: VActTarget::Host,
            button: VActButton::Left,
            clicks: 2,
            aim: VActAim::Outside(VActTarget::SubMatch(1)),
        })],
    )]];
    let selectors = vec![vec![sel("p0", 1, "bubble")]];
    let mut b = decl_bridge(&[PluginTier::FirstParty], decls, selectors);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("host", "watch"));
    let mut bubble = row("content", "");
    bubble.class = Some(Arc::from("bubble extra"));
    b.upsert(4, bubble);
    let mut kids = HashMap::new();
    kids.insert(0, vec![1]);
    kids.insert(1, vec![4]);
    let tree = Flat { kids };
    let resolved = b
        .vacts_resolved(1, &tree, &|n| Some(u64::from(n)), &|_| true)
        .expect("resolved");
    assert_eq!(resolved.actions.len(), 1);
    match resolved.actions[0].steps.first() {
        Some(VActStep::Pointer(p)) => {
            assert_eq!(p.target, VActTarget::Host);
            assert_eq!(p.aim, VActAim::Outside(VActTarget::Sub(4)));
        }
        other => panic!("unexpected step {other:?}"),
    }
}

// ---- synthetic containers (ADR-0029) --------------------------------------------------------

fn group_decl(id: u16, role: SynthRole, name: &str, span: SpanSpec) -> VGroupDecl {
    VGroupDecl {
        on: VGroupOn::Watch(5),
        spec: VGroupSpec {
            owner: gorca_model::VActOwner {
                id: Arc::from("p0"),
                name: Arc::from("P0"),
                first_party: true,
                tainted: false,
            },
            group: gorca_model::VGroup {
                id,
                role,
                name: Arc::from(name),
                span,
            },
        },
    }
}

fn group_sel(id: u16, class: &str) -> gorca_model::VSelector {
    gorca_model::VSelector {
        owner: Arc::from("p0"),
        id,
        tag: None,
        class: Some(Arc::from(class)),
        aria_role: None,
    }
}

fn group_bridge(
    tiers: &[PluginTier],
    decls: Vec<Vec<VGroupDecl>>,
    sels: Vec<Vec<gorca_model::VSelector>>,
) -> PluginBridge {
    let sh = Arc::new(Mutex::new(Shared::default()));
    let metas = tiers
        .iter()
        .enumerate()
        .map(|(i, t)| PluginMeta {
            name: Arc::from(format!("p{i}")),
            tier: *t,
        })
        .collect();
    PluginBridge::new(
        Box::new(Fake {
            metas,
            sh,
            inputs: Vec::new(),
            vact_decls: Vec::new(),
            vact_selectors: Vec::new(),
            vgroup_decls: decls,
            vgroup_selectors: sels,
        }),
        Arc::new(Governor::default()),
        ScopeSpec::default(),
    )
}

fn cls_row(class: &str) -> Row {
    let mut r = row("", "");
    r.role = SemRole::Generic.code();
    r.class = Some(Arc::from(class));
    r
}

/// Parent 1 (`layout`) with children 2..=6: a, b, pane, far a, far b.
fn group_world(b: &mut PluginBridge) -> Flat {
    let mut parent = cls_row("layout");
    parent.dom_id = Some(Arc::from("messages-layout"));
    b.upsert(1, parent);
    b.upsert(2, cls_row("a far"));
    b.upsert(3, cls_row("b"));
    b.upsert(4, cls_row("pane"));
    b.upsert(5, cls_row("far b"));
    b.upsert(6, cls_row("far b"));
    let mut kids = HashMap::new();
    kids.insert(1, vec![2, 3, 4, 5, 6]);
    Flat { kids }
}

// Mirrors the bridge's fallible index map; every engine index has a neutral key here.
#[allow(clippy::unnecessary_wraps)]
fn map_idx(n: u32) -> Option<u64> {
    Some(u64::from(n))
}

#[test]
fn a_container_span_resolves_until_range_and_contiguous_set() {
    use gorca_model::{MemberSpec, SpanSpec, SynthRole};
    let decls = vec![vec![group_decl(
        1,
        SynthRole::Region,
        "Chat header",
        SpanSpec::Until(MemberSpec::FirstChild, 20),
    )]];
    let sels = vec![vec![group_sel(20, "pane")]];
    let mut b = group_bridge(&[PluginTier::FirstParty], decls, sels);
    let tree = group_world(&mut b);
    assert!(b.has_structure());
    assert_eq!(b.structure_parents(), vec![1]);
    assert!(b.take_structure_dirty().contains(&1));
    assert!(b.take_structure_dirty().is_empty());
    let plans = b.groups_for(1, &tree, &map_idx);
    assert_eq!(plans.len(), 1);
    let p = &plans[0];
    assert_eq!(p.role, SynthRole::Region);
    assert_eq!(p.name.as_ref(), "Chat header");
    assert_eq!(p.members, [SrcNodeId(2), SrcNodeId(3)]);
    assert!(!p.tainted);
    assert_eq!(p.plugin.as_ref(), "p0");
    assert_eq!(
        p.key,
        SynthKey::new("p0", SynthKey::anchor_hash("messages-layout"), 1)
    );

    // `range` first-child .. last-match(pane) includes the stop; a `set` needs contiguous
    // matches; a non-contiguous set is refused (SN-1).
    let mk = |span: SpanSpec| {
        let mut b = group_bridge(
            &[PluginTier::FirstParty],
            vec![vec![group_decl(1, SynthRole::Group, "G", span)]],
            vec![vec![group_sel(20, "pane"), group_sel(21, "far")]],
        );
        let tree = group_world(&mut b);
        b.groups_for(1, &tree, &map_idx)
            .into_iter()
            .map(|p| p.members)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        mk(SpanSpec::Range(
            MemberSpec::FirstChild,
            MemberSpec::LastMatch(20)
        )),
        [vec![SrcNodeId(2), SrcNodeId(3), SrcNodeId(4)]]
    );
    assert!(mk(SpanSpec::Set(20)).is_empty(), "one pane is no run");
    assert!(
        mk(SpanSpec::Set(21)).is_empty(),
        "far matches are not contiguous"
    );
    // A `range` whose stop precedes its start is refused.
    assert!(
        mk(SpanSpec::Range(
            MemberSpec::LastMatch(20),
            MemberSpec::FirstChild
        ))
        .is_empty()
    );
}

#[test]
fn tiers_and_limits_decide_which_containers_are_built() {
    use gorca_model::{MemberSpec, SpanSpec, SynthRole};
    let whole = || SpanSpec::Range(MemberSpec::FirstChild, MemberSpec::LastMatch(20));
    let sel = || vec![vec![group_sel(20, "pane")]];
    // T3 (untrusted): advisory only, never built.
    let mut b = group_bridge(
        &[PluginTier::Untrusted],
        vec![vec![group_decl(1, SynthRole::Region, "H", whole())]],
        sel(),
    );
    let tree = group_world(&mut b);
    assert!(b.groups_for(1, &tree, &map_idx).is_empty());
    // T3-trusted: built, tainted; a landmark role is allowed.
    let mut b = group_bridge(
        &[PluginTier::TrustedThirdParty],
        vec![vec![group_decl(1, SynthRole::Navigation, "H", whole())]],
        sel(),
    );
    let tree = group_world(&mut b);
    let plans = b.groups_for(1, &tree, &map_idx);
    assert_eq!(plans.len(), 1);
    assert!(plans[0].tainted);
    // `[plugins] synthetic` off keeps declarations but builds nothing and reports no parents.
    b.set_structure_enabled(false);
    assert!(!b.has_structure());
    assert!(b.structure_parents().is_empty());
    assert!(b.groups_for(1, &tree, &map_idx).is_empty());
    b.set_structure_enabled(true);
    assert_eq!(b.groups_for(1, &tree, &map_idx).len(), 1);

    // A secret member refuses the whole run (SN-4); so does an opaque one for a third party
    // (SC-3), while a first party still sees it.
    let mut b = group_bridge(
        &[PluginTier::FirstParty],
        vec![vec![group_decl(1, SynthRole::Group, "H", whole())]],
        sel(),
    );
    let tree = group_world(&mut b);
    let mut secret = cls_row("b");
    secret.secret = true;
    b.upsert(3, secret);
    assert!(b.groups_for(1, &tree, &map_idx).is_empty());
    let mut b = group_bridge(
        &[PluginTier::TrustedThirdParty],
        vec![vec![group_decl(
            1,
            SynthRole::Group,
            "H",
            SpanSpec::Range(MemberSpec::Node(3), MemberSpec::Node(4)),
        )]],
        sel(),
    );
    let tree = group_world(&mut b);
    let mut opaque = FastSet::default();
    opaque.insert(3);
    b.set_opaque(opaque);
    assert!(b.groups_for(1, &tree, &map_idx).is_empty());
    let mut b = group_bridge(
        &[PluginTier::FirstParty],
        vec![vec![group_decl(
            1,
            SynthRole::Group,
            "H",
            SpanSpec::Range(MemberSpec::Node(3), MemberSpec::Node(4)),
        )]],
        sel(),
    );
    let tree = group_world(&mut b);
    let mut opaque = FastSet::default();
    opaque.insert(3);
    b.set_opaque(opaque);
    assert_eq!(b.groups_for(1, &tree, &map_idx).len(), 1);
}

#[test]
fn partial_overlaps_are_refused_and_nesting_stops_at_depth_two() {
    use gorca_model::{MemberSpec, SpanSpec, SynthRole};
    let m = |n: u32| MemberSpec::Node(u64::from(n));
    // Partial overlap: id 2 spans 3..=5 inside id 1's 2..=6; id 3 spans 4..=5 (nested in both)
    // would be depth 3 and is refused; a partial overlap id 4 spans 5..=6 and is refused.
    let decls = vec![vec![
        group_decl(
            1,
            SynthRole::Group,
            "outer",
            SpanSpec::Range(MemberSpec::FirstChild, m(6)),
        ),
        group_decl(2, SynthRole::Group, "inner", SpanSpec::Range(m(3), m(5))),
        group_decl(3, SynthRole::Group, "deep", SpanSpec::Range(m(4), m(5))),
        group_decl(4, SynthRole::Group, "partial", SpanSpec::Range(m(5), m(6))),
    ]];
    let mut b = group_bridge(&[PluginTier::FirstParty], decls, vec![vec![]]);
    let tree = group_world(&mut b);
    let plans = b.groups_for(1, &tree, &map_idx);
    assert_eq!(plans.len(), 2, "outer + inner; deep and partial refused");
    assert_eq!(plans[0].name.as_ref(), "outer");
    assert_eq!(plans[1].name.as_ref(), "inner");
    // A duplicate span (same owner key or another owner) is refused past the first.
    let mut b = group_bridge(
        &[PluginTier::FirstParty, PluginTier::FirstParty],
        vec![
            vec![group_decl(
                1,
                SynthRole::Group,
                "a",
                SpanSpec::Range(m(2), m(3)),
            )],
            vec![VGroupDecl {
                on: VGroupOn::Watch(5),
                spec: VGroupSpec {
                    owner: gorca_model::VActOwner {
                        id: Arc::from("p1"),
                        name: Arc::from("P1"),
                        first_party: true,
                        tainted: false,
                    },
                    group: gorca_model::VGroup {
                        id: 1,
                        role: SynthRole::Group,
                        name: Arc::from("b"),
                        span: SpanSpec::Range(m(2), m(3)),
                    },
                },
            }],
        ],
        vec![vec![], vec![]],
    );
    let tree = group_world(&mut b);
    assert_eq!(b.groups_for(1, &tree, &map_idx).len(), 1);
}

#[test]
fn one_manifest_declaration_resolves_on_every_matching_parent() {
    use gorca_model::{MemberSpec, SpanSpec, SynthRole};
    let decls = vec![vec![group_decl(
        1,
        SynthRole::Region,
        "Header",
        SpanSpec::Until(MemberSpec::FirstChild, 20),
    )]];
    let sels = vec![vec![group_sel(20, "pane")]];
    let mut b = group_bridge(&[PluginTier::FirstParty], decls, sels);
    let mut p1 = cls_row("layout");
    p1.dom_id = Some(Arc::from("first-parent"));
    let mut p2 = cls_row("layout");
    p2.dom_id = Some(Arc::from("second-parent"));
    b.upsert(1, p1);
    b.upsert(5, p2);
    b.upsert(2, cls_row("a"));
    b.upsert(3, cls_row("b"));
    b.upsert(4, cls_row("pane"));
    b.upsert(6, cls_row("a"));
    b.upsert(7, cls_row("b"));
    b.upsert(8, cls_row("pane"));
    let mut kids = HashMap::new();
    kids.insert(1, vec![2, 3, 4]);
    kids.insert(5, vec![6, 7, 8]);
    let tree = Flat { kids };
    let a = b.groups_for(1, &tree, &map_idx);
    let c = b.groups_for(5, &tree, &map_idx);
    assert_eq!(a.len(), 1);
    assert_eq!(c.len(), 1);
    assert_eq!(a[0].members, [SrcNodeId(2), SrcNodeId(3)]);
    assert_eq!(c[0].members, [SrcNodeId(6), SrcNodeId(7)]);
    assert_eq!(a[0].plugin, c[0].plugin, "one owner");
    assert_ne!(a[0].key, c[0].key, "anchors differ by parent");
}

#[test]
fn guest_group_effects_are_admitted_by_tier_and_withdrawn() {
    use gorca_model::{MemberSpec, SpanSpec, SynthRole};
    let spec = || VGroupSpec {
        owner: gorca_model::VActOwner {
            id: Arc::from("p0"),
            name: Arc::from("P0"),
            first_party: false,
            tainted: false,
        },
        group: gorca_model::VGroup {
            id: 1,
            role: SynthRole::Region,
            name: Arc::from("Chat header"),
            span: SpanSpec::Range(MemberSpec::FirstChild, MemberSpec::Node(3)),
        },
    };
    let mk_done = |t: u64, groups: Vec<GroupEffect>| Reply {
        plugin: 0,
        t,
        targets: vec![1],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups,
            reads: vec![1],
            overflow: false,
            exec_us: 0,
        },
    };
    // T3: advisory only, counted, never built.
    let (mut b, sh) = bridge(&[PluginTier::Untrusted]);
    b.upsert(1, cls_row("layout watch"));
    b.background(&tree());
    let t = {
        let mut s = sh.lock().unwrap();
        let t = s.jobs[0].1.t;
        s.replies.push(mk_done(
            t,
            vec![GroupEffect::Group {
                parent: 1,
                spec: spec(),
            }],
        ));
        t
    };
    let _ = t;
    assert!(b.drain());
    assert_eq!(b.stats().structure_advisory, 1);
    let mut kids = HashMap::new();
    kids.insert(1, vec![2, 3]);
    let tree = Flat { kids };
    assert!(b.groups_for(1, &tree, &map_idx).is_empty());

    // T3-trusted: built and tainted; `ungroup` withdraws it.
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    b.upsert(1, cls_row("layout watch"));
    b.upsert(2, cls_row("a"));
    b.upsert(3, cls_row("b"));
    b.upsert(4, cls_row("pane"));
    let mut kids = HashMap::new();
    kids.insert(1, vec![2, 3, 4]);
    let tree = Flat { kids };
    b.background(&tree);
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(mk_done(
        t,
        vec![GroupEffect::Group {
            parent: 1,
            spec: spec(),
        }],
    ));
    assert!(b.drain());
    assert_eq!(b.stats().structure_groups, 1);
    let plans = b.groups_for(1, &tree, &map_idx);
    assert_eq!(plans.len(), 1);
    assert!(plans[0].tainted);
    assert_eq!(plans[0].members, [SrcNodeId(2), SrcNodeId(3)]);
    // The next call re-declares nothing: the guest claim is dropped with the token? No — it
    // stays until an explicit `ungroup`.
    b.background(&tree);
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock()
        .unwrap()
        .replies
        .push(mk_done(t, vec![GroupEffect::Ungroup { parent: 1, id: 1 }]));
    assert!(b.drain());
    assert!(b.groups_for(1, &tree, &map_idx).is_empty());
}

#[test]
fn default_plugin_fact_sources_map_tiers_and_respect_safe_mode() {
    let metas = vec![
        PluginMeta {
            name: Arc::from("fp"),
            tier: PluginTier::FirstParty,
        },
        PluginMeta {
            name: Arc::from("tp"),
            tier: PluginTier::TrustedThirdParty,
        },
        PluginMeta {
            name: Arc::from("ut"),
            tier: PluginTier::Untrusted,
        },
    ];
    let specs = default_fact_sources(&metas, GrantPolicy::default());
    assert_eq!(specs.len(), 3);
    let fp = specs[0].as_ref().expect("first-party spec");
    assert_eq!(fp.identity.tier, gorca_model::sem::TrustTier::T2FirstParty);
    assert_eq!(fp.descriptor.class, gorca_model::sem::SourceClass::Inferred);
    assert_eq!(fp.descriptor.anchors, gorca_fact_api::AnchorKinds::NONE);
    assert_eq!(fp.grant.class, gorca_model::sem::SourceClass::Inferred);
    assert_eq!(
        specs[1].as_ref().expect("trusted spec").identity.tier,
        gorca_model::sem::TrustTier::T3Untrusted
    );
    assert_eq!(
        specs[2].as_ref().expect("untrusted spec").identity.tier,
        gorca_model::sem::TrustTier::T3Untrusted
    );
    // Safe mode leaves every plugin without a grant (no source, no facts).
    let safe = default_fact_sources(&metas, GrantPolicy::new(true));
    assert!(safe.iter().all(Option::is_none));
}

#[test]
fn safe_mode_refuses_plugin_sources_and_scoped_names_stay_ordered() {
    use crate::fact_runtime::{FactEngine, app_scope};
    use gorca_model::{AppId, ConnectorId};

    let app = AppId {
        connector: ConnectorId(1),
        serial: 2,
    };
    let scope = app_scope(app);
    let metas = vec![PluginMeta {
        name: Arc::from("fp"),
        tier: PluginTier::FirstParty,
    }];
    let safe_engine = FactEngine::new(true);
    let mut safe_sources = PluginSources::register(
        &safe_engine,
        scope,
        &metas,
        default_fact_sources(&metas, safe_engine.grant_policy()),
    );
    assert_eq!(safe_sources.source_of(0), None);
    safe_sources.release();
    assert!(safe_engine.health().is_empty());

    let engine = FactEngine::new(false);
    let mut sources = PluginSources::register(
        &engine,
        scope,
        &metas,
        default_fact_sources(&metas, engine.grant_policy()),
    );
    assert!(sources.source_of(0).is_some());
    assert_eq!(engine.source_directory().len(), 1);
    let name = scoped_source_name("fp", scope);
    assert!(name.starts_with("fp#"));
    assert!(name.as_ref() < "fp0");
    let other_scope = Scope {
        app: AppId {
            connector: ConnectorId(1),
            serial: 3,
        },
        doc: None,
        site: None,
        tab: None,
    };
    assert_ne!(name, scoped_source_name("fp", other_scope));
    let doc_scope = Scope {
        doc: Some(7),
        ..scope
    };
    assert_ne!(name, scoped_source_name("fp", doc_scope));
    sources.release();
    assert!(engine.source_directory().is_empty());
    assert!(engine.health().is_empty());
}

/// AP-2: a text-only change never triggers a third-party derive; an attribute change does.
#[test]
fn ap2_a_text_only_change_does_not_trigger_a_third_party() {
    let (mut b, _sh) = bridge(&[PluginTier::TrustedThirdParty]);
    b.upsert(0, row("root", ""));
    let mut r = row("Alice", "watch");
    r.text = Some(Arc::from("a"));
    b.upsert(1, r.clone());
    assert_eq!(b.pending_len(), 1, "attach triggers");
    b.background(&tree());
    assert_eq!(b.pending_len(), 0);
    r.text = Some(Arc::from("b"));
    b.upsert(1, r.clone());
    assert_eq!(
        b.pending_len(),
        0,
        "text-only change never triggers a third party"
    );
    r.class = Some(Arc::from("watch changed"));
    b.upsert(1, r);
    assert_eq!(b.pending_len(), 1, "an attribute change triggers");
    // A first party still sees text changes on its live tokens (the old behaviour).
    let (mut f, _) = bridge(&[PluginTier::FirstParty]);
    f.upsert(0, row("root", ""));
    let mut r = row("Alice", "watch");
    r.text = Some(Arc::from("a"));
    f.upsert(1, r.clone());
    f.background(&tree());
    r.text = Some(Arc::from("b"));
    f.upsert(1, r);
    assert_eq!(f.pending_len(), 1);
}

/// AP-3 / 12g review M1: a reply for a job already in flight when a terminal node arrives is
/// dropped: no fact, no live token, no later job; the runner is told to cancel third parties.
#[test]
fn ap3_an_in_flight_third_party_reply_is_dropped_after_a_terminal() {
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("Alice", "watch"));
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    // The terminal row arrives while the job is still in the runner.
    let mut term = row("Terminal", "");
    term.role = SemRole::Terminal.code();
    b.upsert(2, term);
    assert_eq!(b.live_len(), 0);
    assert_eq!(
        sh.lock().unwrap().cancel_calls,
        1,
        "the runner is told to end third parties"
    );
    // The late reply is admitted as nothing.
    sh.lock().unwrap().replies.push(done(
        0,
        job.t,
        1,
        vec![name_effect(1, "LEAKED FROM TERMINAL", true)],
        vec![1],
    ));
    b.drain();
    let ops = b.take_ops();
    assert!(
        !ops.iter().any(|o| matches!(o, FactOp::Patch { .. })),
        "no fact from a terminal scope: {ops:?}"
    );
    assert_eq!(b.live_len(), 0, "no live token is recreated");
    assert!(b.stats().terminal_dropped >= 1);
    // A later attribute change does not schedule the third party again.
    let mut r = row("Alice", "watch changed");
    r.class = Some(Arc::from("watch changed"));
    b.upsert(1, r);
    assert_eq!(b.pending_len(), 0);
    b.background(&tree());
    assert_eq!(
        sh.lock().unwrap().jobs.len(),
        1,
        "no job after the terminal"
    );
}

/// M1: a reply for a target that became opaque while the job was in flight is dropped too.
#[test]
fn a_reply_for_a_target_behind_a_new_boundary_is_dropped() {
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("Alice", "watch"));
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    let mut opaque = FastSet::default();
    opaque.insert(1);
    b.set_opaque(opaque);
    sh.lock().unwrap().replies.push(done(
        0,
        job.t,
        1,
        vec![name_effect(1, "LEAKED", true)],
        vec![1],
    ));
    b.drain();
    assert!(
        !b.take_ops()
            .iter()
            .any(|o| matches!(o, FactOp::Patch { .. })),
        "no fact across the boundary"
    );
    assert_eq!(b.live_len(), 0);
}

/// M1 / G-25 (partial, annotated honestly per r2 SF-2): this exercises post-terminal
/// quiescence — after the Terminal row and its latch, 10k name/text upserts of the terminal row
/// and an opaque-set enter/leave schedule no third-party job. It is not the full gate's
/// pre-terminal 10k text-change/s storm on a terminal-like node (app rows carry `Row.text =
/// None`) and measures no keypress latency; see ADR-0031 12g status.
#[test]
fn g25_post_terminal_upserts_schedule_no_third_party_work() {
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("Alice", "watch"));
    b.background(&tree());
    assert_eq!(sh.lock().unwrap().jobs.len(), 1, "pre-terminal derive");
    let mut term = row("Terminal", "watch");
    term.role = SemRole::Terminal.code();
    b.upsert(2, term.clone());
    b.background(&tree());
    let jobs_after_terminal = sh.lock().unwrap().jobs.len();
    // An opaque boundary entering and leaving around the terminal is inert for the third
    // party: the terminal gate still hides its matches.
    let mut opaque = FastSet::default();
    opaque.insert(1);
    b.set_opaque(opaque);
    b.set_opaque(FastSet::default());
    for i in 0..10_000u32 {
        let mut r = term.clone();
        r.name = Some(Arc::from(format!("Terminal {i}")));
        r.text = Some(Arc::from(i.to_string()));
        b.upsert(2, r);
    }
    b.upsert(1, row("Alice", "watch changed"));
    assert_eq!(b.pending_len(), 0, "no pending third-party work");
    b.background(&tree());
    assert_eq!(
        sh.lock().unwrap().jobs.len(),
        jobs_after_terminal,
        "0 derive calls caused by the terminal storm"
    );
    assert_eq!(b.live_len(), 0, "no live third-party token");
}

/// AP-3 / 12g: an application scope that contains a terminal node runs no third-party plugin.
#[test]
fn ap3_a_terminal_node_ends_third_parties_in_the_scope() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty, PluginTier::TrustedThirdParty]);
    b.upsert(0, row("root", ""));
    let mut term = row("Terminal", "watch");
    term.role = SemRole::Terminal.code();
    b.upsert(1, term);
    assert_eq!(b.pending_len(), 1, "only the first party is dirty");
    b.background(&tree());
    let jobs = sh.lock().unwrap().jobs.clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].1.plugin, 0,
        "no third-party job on a terminal scope"
    );
    // A terminal row arriving after a third party had a live token ends it.
    let (mut b, sh) = bridge(&[PluginTier::TrustedThirdParty]);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("Alice", "watch"));
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, job.t, 1, vec![name_effect(1, "x", true)], vec![1]));
    assert!(b.drain());
    assert_eq!(b.live_len(), 1);
    let mut term = row("Terminal", "watch");
    term.role = SemRole::Terminal.code();
    b.upsert(2, term);
    let ops = b.take_ops();
    assert!(
        ops.iter().any(|o| matches!(o, FactOp::Retract { .. })),
        "live third-party facts are retracted: {ops:?}"
    );
    b.background(&tree());
    assert_eq!(
        sh.lock().unwrap().jobs.len(),
        1,
        "no further third-party job"
    );
}

#[test]
fn select_codes_map_to_the_select_value() {
    use gorca_fuse::{Val, Write};
    use gorca_model::sem::Select;
    let sel = |code| {
        let Some(Write::Val(Val::Select(s))) = to_write(Group::Select, &FactValue::Code(code))
        else {
            return None;
        };
        Some(s)
    };
    assert_eq!(sel(1), Some(Select::Off));
    assert_eq!(sel(2), Some(Select::On));
    assert_eq!(sel(0), Some(Select::NotSelectable));
    assert_eq!(sel(9), None, "unknown Select code is dropped, not guessed");
}

#[test]
fn check_codes_map_to_the_check_value() {
    use gorca_fuse::{Val, Write};
    use gorca_model::sem::{Check, Select};
    let chk = |code| {
        let Some(Write::Val(Val::Check(c))) = to_write(Group::Check, &FactValue::Code(code)) else {
            return None;
        };
        Some(c)
    };
    assert_eq!(chk(0), Some(Check::NotCheckable));
    assert_eq!(chk(1), Some(Check::Off));
    assert_eq!(chk(2), Some(Check::On));
    assert_eq!(chk(3), Some(Check::Mixed));
    assert_eq!(chk(9), None, "unknown Check code is dropped, not guessed");
    assert_eq!(chk(256), None, "out-of-range Check code is dropped");
    // Select, Name and Role keep their existing mapping.
    assert!(matches!(
        to_write(Group::Select, &FactValue::Code(2)),
        Some(Write::Val(Val::Select(Select::On)))
    ));
    assert!(matches!(
        to_write(Group::Name, &FactValue::Text(Arc::from("Go"))),
        Some(Write::Val(Val::Name(_)))
    ));
    assert!(matches!(
        to_write(Group::Role, &FactValue::Code(SemRole::Checkbox.code())),
        Some(Write::Val(Val::Role(SemRole::Checkbox)))
    ));
    assert!(matches!(
        to_write(Group::Check, &FactValue::Absent),
        Some(Write::Absent(Group::Check))
    ));
    assert!(to_write(Group::Check, &FactValue::Text(Arc::from("on"))).is_none());
}

#[test]
fn vaction_sub_match_skips_unjoined_nodes_and_takes_the_first_joined_real_target() {
    use gorca_model::{VActKind, VActStep, VActTarget};
    let decls = vec![vec![decl(
        "p0",
        1,
        VActKind::OpenMenu,
        vec![VActStep::Pointer(gorca_model::VActPointer {
            target: VActTarget::SubMatch(1),
            button: gorca_model::VActButton::Right,
            clicks: 1,
            aim: gorca_model::VActAim::Centre,
        })],
    )]];
    let selectors = vec![vec![sel("p0", 1, "message-content-wrapper")]];
    let mut b = decl_bridge(&[PluginTier::FirstParty], decls, selectors);
    b.upsert(0, row("root", ""));
    b.upsert(1, row("Message", "watch"));
    // The first BFS match is a RunLayer-like leaf without a transport key; a second one is
    // the real joined wrapper. The selector must skip the first and pick the second.
    let mut run = row("text", "");
    run.class = Some(Arc::from("message-content-wrapper"));
    let mut real = row("wrapper", "");
    real.class = Some(Arc::from("message-content-wrapper"));
    b.upsert(4, run);
    b.upsert(5, real);
    let mut kids = HashMap::new();
    kids.insert(0, vec![1]);
    kids.insert(1, vec![4, 5]);
    let tree = Flat { kids };
    let joined = |n: u32| n == 5;
    let resolved = b
        .vacts_resolved(1, &tree, &|n| Some(u64::from(n) + 100), &joined)
        .expect("resolved action");
    assert_eq!(resolved.actions.len(), 1);
    match resolved.actions[0].steps.first() {
        Some(VActStep::Pointer(p)) => assert_eq!(p.target, VActTarget::Sub(105)),
        other => panic!("unexpected step {other:?}"),
    }
    // No joined match at all: the action is dropped, never resolved to the unjoined leaf.
    let none_joined = |_: u32| false;
    assert!(
        b.vacts_resolved(1, &tree, &|n| Some(u64::from(n) + 100), &none_joined)
            .is_none()
    );
}

#[test]
fn invalidation_of_the_token_that_hid_a_node_retracts_the_hide() {
    use gorca_fuse::{Val, Write};
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    sh.lock().unwrap().replies.push(done_hides(
        0,
        t,
        1,
        vec![HideEffect {
            node: 1,
            hide: true,
        }],
        vec![1],
    ));
    assert!(b.drain());
    assert!(matches!(
        b.take_ops().as_slice(),
        [FactOp::Patch {
            node: 1,
            write: Write::Val(Val::Flags(f)),
            ..
        }] if *f == SemFlags::HIDDEN
    ));
    // The node changed: the old token's fact is retracted so the fused flag returns to the
    // observed one.
    b.touch(1);
    let ops = b.take_ops();
    assert!(
        ops.iter().any(|o| matches!(
            o,
            FactOp::Retract {
                node: 1,
                plugin: 0,
                group: Group::Flags,
                patch: true
            }
        )),
        "{ops:?}"
    );
}

#[test]
fn replacing_or_invalidating_one_token_keeps_a_hide_another_live_token_asserts() {
    use gorca_fuse::{Val, Write};
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let t = sh.lock().unwrap().jobs[0].1.t;
    let hide = |node: u32| HideEffect { node, hide: true };
    // Token A (target 1, reads [1, 2]) hides node 2.
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t,
        targets: vec![1],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: vec![hide(2)],
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![1, 2],
            overflow: false,
            exec_us: 0,
        },
    });
    assert!(b.drain());
    assert!(matches!(
        b.take_ops().as_slice(),
        [FactOp::Patch {
            node: 2,
            write: Write::Val(Val::Flags(f)),
            ..
        }] if *f == SemFlags::HIDDEN
    ));
    // Token B (target 2, reads [2, 3]) of the same plugin asserts the same hide.
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t,
        targets: vec![2],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: vec![hide(2)],
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![2, 3],
            overflow: false,
            exec_us: 0,
        },
    });
    assert!(b.drain());
    let _ = b.take_ops();
    // A re-derives without the hide: B still asserts it, so no Retract is emitted.
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t,
        targets: vec![1],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 0,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![1, 2],
            overflow: false,
            exec_us: 0,
        },
    });
    assert!(b.drain());
    assert!(b.take_ops().is_empty(), "B still owns the hide on node 2");
    // A is invalidated by a node only A read; B still asserts the hide -> no Retract.
    b.touch(1);
    assert!(
        b.take_ops().is_empty(),
        "B still owns the hide after A drops"
    );
    // B is invalidated by a node only B read; now the hide is retracted once.
    b.touch(3);
    let ops = b.take_ops();
    assert_eq!(
        ops.iter()
            .filter(|o| matches!(
                o,
                FactOp::Retract {
                    node: 2,
                    plugin: 0,
                    group: Group::Flags,
                    patch: true
                }
            ))
            .count(),
        1,
        "{ops:?}"
    );
}

#[test]
fn unsupported_selector_hides_are_counted_not_silently_lost() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs[0].clone();
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: job.t,
        targets: vec![1],
        body: ReplyBody::Done {
            effects: Vec::new(),
            hides: Vec::new(),
            hides_unsupported: 2,
            extents: Vec::new(),
            vacts: Vec::new(),
            groups: Vec::new(),
            reads: vec![1],
            overflow: false,
            exec_us: 0,
        },
    });
    assert!(b.drain());
    assert_eq!(b.stats().hide_unsupported, 2);
    assert_eq!(b.stats().hides, 0);
    assert!(b.take_ops().is_empty());
}

#[test]
fn hide_is_an_s1_existence_patch_for_trusted_tiers_and_advisory_for_untrusted() {
    use gorca_fuse::{Val, Write};
    for (tier, admitted) in [
        (PluginTier::FirstParty, true),
        (PluginTier::TrustedThirdParty, true),
        (PluginTier::Untrusted, false),
    ] {
        let (mut b, sh) = bridge(&[tier]);
        populate(&mut b);
        b.background(&tree());
        let t = sh.lock().unwrap().jobs[0].1.t;
        sh.lock().unwrap().replies.push(done_hides(
            0,
            t,
            1,
            vec![HideEffect {
                node: 1,
                hide: true,
            }],
            vec![1],
        ));
        assert!(b.drain());
        let ops = b.take_ops();
        if admitted {
            match ops.as_slice() {
                [
                    FactOp::Patch {
                        node: 1,
                        write: Write::Val(Val::Flags(f)),
                        ..
                    },
                ] => assert_eq!(*f, SemFlags::HIDDEN),
                other => panic!("{tier:?}: unexpected ops {other:?}"),
            }
            assert_eq!(b.stats().hides, 1);
            assert_eq!(b.stats().hide_advisory, 0);
        } else {
            assert!(ops.is_empty(), "{tier:?}: advisory hide must not apply");
            assert_eq!(b.stats().hides, 0);
            assert_eq!(b.stats().hide_advisory, 1);
        }
    }
}

#[test]
fn unhide_retracts_only_the_plugins_own_hide_across_live_tokens() {
    use gorca_fuse::{Val, Write};
    let (mut b, sh) = bridge(&[PluginTier::FirstParty, PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let jobs = sh.lock().unwrap().jobs.clone();
    assert_eq!(jobs.len(), 2);
    let t0 = jobs.iter().find(|(_, j)| j.plugin == 0).unwrap().1.t;
    let t1 = jobs.iter().find(|(_, j)| j.plugin == 1).unwrap().1.t;
    sh.lock().unwrap().replies.push(done_hides(
        0,
        t0,
        1,
        vec![HideEffect {
            node: 1,
            hide: true,
        }],
        vec![1],
    ));
    assert!(b.drain());
    let ops = b.take_ops();
    assert!(matches!(
        ops.as_slice(),
        [FactOp::Patch {
            node: 1,
            write: Write::Val(Val::Flags(f)),
            ..
        }] if *f == SemFlags::HIDDEN
    ));
    // Another plugin's unhide names the same node: it retracts nothing of plugin 0.
    sh.lock().unwrap().replies.push(done_hides(
        1,
        t1,
        2,
        vec![HideEffect {
            node: 1,
            hide: false,
        }],
        vec![1, 2],
    ));
    assert!(b.drain());
    assert!(b.take_ops().is_empty());
    // The hide's own plugin unhides it from another target's token: only its own claim ends.
    sh.lock().unwrap().replies.push(done_hides(
        0,
        t0,
        2,
        vec![HideEffect {
            node: 1,
            hide: false,
        }],
        vec![1, 2],
    ));
    assert!(b.drain());
    let ops = b.take_ops();
    assert!(matches!(
        ops.as_slice(),
        [FactOp::Retract {
            node: 1,
            plugin: 0,
            group: Group::Flags,
            patch: true
        }]
    ));
    // Invalidation of the old token no longer retracts a hide it no longer owns.
    b.touch(1);
    assert!(!b.take_ops().iter().any(|o| matches!(
        o,
        FactOp::Retract {
            node: 1,
            plugin: 0,
            group: Group::Flags,
            ..
        }
    )));
}

fn hint_effect(node: u32, group: HintGroup, text: &str) -> FactEffect {
    FactEffect {
        node,
        group: group.code(),
        value: Some(FactValue::Text(Arc::from(text))),
        patch: false,
    }
}

fn admit_one_effect(
    b: &mut PluginBridge,
    sh: &Arc<Mutex<Shared>>,
    effect: FactEffect,
    reads: Vec<u32>,
) {
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs.last().unwrap().clone();
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, job.t, 1, vec![effect], reads));
    assert!(b.drain());
}

#[test]
fn plugin_nav_hint_is_advisory_with_provenance_and_hedging_by_tier() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    admit_one_effect(
        &mut b,
        &sh,
        hint_effect(
            1,
            HintGroup::NavQuicknavHint,
            r#"{"class_code":4,"priority_milli":500,"confidence_milli":950}"#,
        ),
        vec![1],
    );
    let ops = b.take_ops();
    let [
        FactOp::Hint {
            node,
            source,
            entry,
            ..
        },
    ] = ops.as_slice()
    else {
        panic!("expected one hint op, got {ops:?}");
    };
    assert_eq!(*node, 1);
    assert_eq!(&**source, "p0");
    assert_eq!(entry.group, HintGroup::NavQuicknavHint);
    assert_eq!(
        entry.value,
        HintValue::Nav(NavHint {
            class_code: 4,
            priority_milli: 500,
            confidence_milli: 950,
        })
    );
    assert_eq!(entry.tier, TrustTier::T2FirstParty);
    assert!(!entry.hedged, "first-party high-confidence nav hint");
    assert_eq!(entry.p_milli, 850);

    let (mut b, sh) = bridge(&[PluginTier::Untrusted]);
    populate(&mut b);
    admit_one_effect(
        &mut b,
        &sh,
        hint_effect(
            1,
            HintGroup::DescriptionAnnotation,
            "generated image description",
        ),
        vec![1],
    );
    let ops = b.take_ops();
    let [FactOp::Hint { entry, .. }] = ops.as_slice() else {
        panic!("expected one annotation op, got {ops:?}");
    };
    assert_eq!(entry.group, HintGroup::DescriptionAnnotation);
    assert_eq!(
        entry.value,
        HintValue::Text(Arc::from("generated image description"))
    );
    assert_eq!(entry.tier, TrustTier::T3Untrusted);
    assert!(entry.hedged, "untrusted and annotation hints are hedged");
    assert_eq!(entry.p_milli, gorca_model::sem::PROBABLE_MILLI);
}

#[test]
fn invalid_plugin_hints_fail_closed_to_unsupported_without_facts() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs.last().unwrap().clone();
    let effects = vec![
        hint_effect(1, HintGroup::NavQuicknavHint, "not json"),
        hint_effect(
            1,
            HintGroup::NavLandmarkHint,
            r#"{"class_code":1,"priority_milli":1001,"confidence_milli":500}"#,
        ),
        hint_effect(1, HintGroup::DescriptionAnnotation, "   "),
        FactEffect {
            node: 1,
            group: HintGroup::DescriptionAnnotation.code(),
            value: Some(FactValue::Text(Arc::from("patch not allowed"))),
            patch: true,
        },
    ];
    sh.lock()
        .unwrap()
        .replies
        .push(done(0, job.t, 1, effects, vec![1]));
    assert!(b.drain());
    let ops = b.take_ops();
    assert!(ops.is_empty(), "no malformed hint became an op: {ops:?}");
    assert_eq!(b.stats().facts, 0);
    assert!(b.stats().unsupported >= 4, "stats: {:?}", b.stats());
}

#[test]
fn plugin_hints_retract_when_the_token_drops_and_clear_on_mask() {
    let (mut b, sh) = bridge(&[PluginTier::FirstParty]);
    populate(&mut b);
    admit_one_effect(
        &mut b,
        &sh,
        hint_effect(
            1,
            HintGroup::NavLandmarkHint,
            r#"{"class_code":8,"priority_milli":400,"confidence_milli":950}"#,
        ),
        vec![1],
    );
    let ops = b.take_ops();
    assert!(matches!(ops.as_slice(), [FactOp::Hint { .. }]));
    // A new reply for the same target no longer asserts the hint: the old token drops it.
    b.background(&tree());
    let (_, job) = sh.lock().unwrap().jobs.last().unwrap().clone();
    sh.lock().unwrap().replies.push(done(
        0,
        job.t,
        1,
        vec![name_effect(1, "chat", false)],
        vec![1],
    ));
    assert!(b.drain());
    let ops = b.take_ops();
    assert!(
        ops.iter().any(|op| matches!(
            op,
            FactOp::HintRetract {
                node: 1,
                group: HintGroup::NavLandmarkHint,
                source,
                ..
            } if &**source == "p0"
        )),
        "dropped token retracts its hint: {ops:?}"
    );
    assert!(!ops.iter().any(|op| matches!(op, FactOp::Hint { .. })));

    // Masking emits HintClear for the plugin source.
    admit_one_effect(
        &mut b,
        &sh,
        hint_effect(1, HintGroup::DescriptionAnnotation, "annotation"),
        vec![1],
    );
    b.take_ops();
    sh.lock().unwrap().replies.push(Reply {
        plugin: 0,
        t: 0,
        targets: vec![],
        body: ReplyBody::Masked,
    });
    assert!(b.drain());
    let ops = b.take_ops();
    assert!(
        ops.iter().any(|op| matches!(
            op,
            FactOp::HintClear { plugin: 0, source } if &**source == "p0"
        )),
        "mask clears plugin hints: {ops:?}"
    );
}
