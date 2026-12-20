// SPDX-License-Identifier: GPL-3.0-or-later
//! W5: find in page, next match at 100k nodes (warm index). The cold index build is reported
//! separately and not gated. Run the strict gate on a quiet host:
//!
//! `cargo test --release -p gorca-core --lib find::latency_tests -- --ignored --nocapture`
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::unreadable_literal,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use gorca_doc::web::{DocOp, DocWriter, WebDoc, channel, synth};
use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind};
use gorca_model::{AppId, ConnectorId, DocId, Epoch, LocalId, NodeKey};
use gorca_rt::{EpochCell, mpsc};

use super::build_doc_index;
use crate::browse::WebMode;
use crate::commands::CoreCmd;
use crate::directory::MirrorDirectory;
use crate::doc_actor::{DocDirectory, DocHandle, DocNotice, WebJoin};
use crate::mode::ModeKeys;
use crate::reader::{Reader, ReaderMsg};

fn app() -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial: 1,
    }
}

struct Big {
    reader: Reader,
    writer: DocWriter,
    epoch: Arc<EpochCell>,
    now: Instant,
    cold: Duration,
    folded: usize,
    text: usize,
    truncated: bool,
}

fn big(nodes: usize) -> Big {
    let docs = Arc::new(DocDirectory::new());
    let join = Arc::new(WebJoin::new());
    let (mut writer, read) = channel(11);
    let spec = crate::doc_actor::legacy_sem_tests::fuse_spec(synth::page(nodes, 5));
    writer
        .apply(DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(spec),
        })
        .unwrap();
    writer.publish();
    let (ctl, _ctl_rx) = mpsc::channel(4);
    let (ev, _ev_rx) = mpsc::channel(4);
    let root = read.with(WebDoc::root).unwrap();
    let rev = read.with(WebDoc::revision);
    docs.insert(DocHandle {
        doc: DocId(1),
        app: app(),
        root: NodeKey {
            app: app(),
            local: LocalId(1),
        },
        engine: gorca_model::WebEngine::None,
        read: read.clone(),
        ctl,
        events: ev,
        orphans: Arc::default(),
        repair_flag: Arc::default(),
        timeline: Arc::default(),
    });
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let mut reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_web(Arc::clone(&docs), Arc::clone(&join));
    let now = Instant::now();
    reader.handle(ReaderMsg::Doc(DocNotice::WebApp { app: app() }), now);
    join.set(
        NodeKey {
            app: app(),
            local: LocalId(1),
        },
        (DocId(1), root),
    );
    reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged {
            node: NodeKey {
                app: app(),
                local: LocalId(1),
            },
        }),
        now,
    );
    assert!(matches!(reader.web_mode(), WebMode::Browse { .. }));

    // Cold index build from one snapshot; the snapshot is dropped before the warm series.
    let snap = read.snapshot();
    let t = Instant::now();
    let index = build_doc_index(&snap, &AtomicU64::new(0), 0).expect("index");
    let cold = t.elapsed();
    let folded = index.folded_scalars();
    let text = index.orig().len();
    let truncated = index.is_truncated();
    drop(snap);
    reader.find.store_doc(DocId(1), rev, Arc::new(index));
    reader.last_find_query = Some("alpha".to_owned());

    Big {
        reader,
        writer,
        epoch,
        now,
        cold,
        folded,
        text,
        truncated,
    }
}

impl Big {
    fn press(&mut self, cmd: CoreCmd) -> Duration {
        self.now += Duration::from_millis(40);
        let msg = ReaderMsg::Key(KeyIntent {
            event: KeyEvent {
                keycode: 1,
                keysym: 1,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            class: KeyClass::Command(cmd.id()),
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: self.now,
            epoch: Epoch(self.epoch.current().0 + 1),
        });
        let t = Instant::now();
        let fx = self.reader.handle(msg, self.now);
        let d = t.elapsed();
        assert!(!fx.is_empty(), "{cmd:?} spoke nothing");
        d
    }
}

fn pct(v: &mut [Duration], p: f64) -> Duration {
    v.sort_unstable();
    let i = ((v.len() as f64 * p).ceil() as usize).clamp(1, v.len()) - 1;
    v[i]
}

#[test]
#[ignore = "release-mode gate run: cargo test --release -p gorca-core --lib find::latency_tests -- --ignored --nocapture"]
fn gates_w5_find_next_on_100k_nodes_with_a_warm_index() {
    let mut b = big(100_000);
    // Confirm the page carries the query and the index is complete (not truncated).
    assert!(!b.truncated, "100k page should fit under the index cap");
    assert!(b.folded > 0);
    eprintln!(
        "W5 100k nodes: folded {} scalars ({} orig), cold build {:?}",
        b.folded, b.text, b.cold
    );
    // Warm the cache and the reader line cache.
    for _ in 0..20 {
        b.press(CoreCmd::BrowseFindNext);
    }
    let mut forward = Vec::with_capacity(400);
    for _ in 0..400 {
        forward.push(b.press(CoreCmd::BrowseFindNext));
    }
    let f_p50 = pct(&mut forward, 0.5);
    let f_p99 = pct(&mut forward, 0.99);
    let mut backward = Vec::with_capacity(400);
    for _ in 0..400 {
        backward.push(b.press(CoreCmd::BrowseFindPrev));
    }
    let b_p50 = pct(&mut backward, 0.5);
    let b_p99 = pct(&mut backward, 0.99);
    eprintln!("W5 warm find next: p50 {f_p50:?} p99 {f_p99:?}; prev: p50 {b_p50:?} p99 {b_p99:?}");
    // Ceiling 5 ms, target 2 ms (ADR-0034 W5).
    let bound = Duration::from_millis(2);
    assert!(
        f_p99 < bound && b_p99 < bound,
        "W5 warm p99 over {bound:?}: next {f_p99:?}, prev {b_p99:?}"
    );
    assert!(b.writer.doc().len() >= 100_000);
}
