// SPDX-License-Identifier: GPL-3.0-or-later
// S-10 CH4 cross-sink secret-canary sweep for find.
//
// This file is appended to `crates/gorca-core/src/browse/tests.rs` inside the clean snapshot by
// `tests/chooser/run_s10.sh`, so it has the browse test rig and the in-crate visibility needed
// to inspect cached find indexes, speech history, find history and captured tracing events.

use std::sync::{Mutex, PoisonError};

const S10_CANARY: &str = "S10-CANARY-4f9c2d";
const S10_SECRET_TOKEN: &str = "ghp_S10CANARY4f9c2d";

struct S10Capture {
    events: Arc<Mutex<Vec<String>>>,
}

struct S10Visit {
    fields: Vec<String>,
}

impl tracing::field::Visit for S10Visit {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.fields.push(format!("{}={value:?}", field.name()));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        self.fields.push(format!("{}={value}", field.name()));
    }
}

impl tracing::Subscriber for S10Capture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut v = S10Visit { fields: Vec::new() };
        event.record(&mut v);
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(v.fields.join(" "));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

fn s10_canary_page() -> Vec<DocDelta> {
    use gorca_model::sem::{Group, GroupMask, SemFlags, SemRole};
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Canary page"));
    // A visible paragraph with an inline secret field whose value and child text are the canary.
    let para = block(src(2, Role::Paragraph, Some(1002)));
    let mut before = run(4, "visible before");
    before.local = Some(LocalId(1004));
    let mut after = run(5, " visible after");
    after.local = Some(LocalId(1005));
    let mut rec = gorca_model::sem::SrcRecord::default();
    rec.sem.role = SemRole::TextBox;
    rec.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    rec.name = Some(Arc::from("Password"));
    rec.known = GroupMask::EMPTY.with(Group::Role).with(Group::Flags);
    let mut field = src(3, Role::TextEntry, Some(1003));
    field.rec = Some(Arc::new(rec));
    field.synth_role = SemRole::TextBox;
    field.name = Some(Arc::from("Password"));
    field.states |= StateSet::FOCUSABLE | StateSet::EDITABLE;
    let secret_child = run(6, S10_CANARY);
    // Visible text before the X-11 lines stays searchable.
    let needle_para = block(src(7, Role::Paragraph, Some(1007)));
    let needle = run(8, "needle visible line");
    // X-11 lines: a password prompt plus the next 3 lines and a token assignment are dropped.
    let prompt_para = block(src(9, Role::Paragraph, Some(1009)));
    let prompt = run(10, &format!("Password: {S10_CANARY}"));
    let token_para = block(src(11, Role::Paragraph, Some(1011)));
    let token = run(12, &format!("token = {S10_SECRET_TOKEN}"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            body,
            para,
            before,
            field,
            after,
            secret_child,
            needle_para,
            needle,
            prompt_para,
            prompt,
            token_para,
            token,
        ]),
        kids(1, &[2, 7, 9, 11]),
        kids(2, &[4, 3, 5]),
        kids(3, &[6]),
        kids(7, &[8]),
        kids(9, &[10]),
        kids(11, &[12]),
        DocDelta::Settled { batch: 1 },
    ]
}

fn s10_history_text(r: &Rig) -> String {
    r.reader
        .cmd
        .quick
        .history
        .chooser_entries()
        .iter()
        .map(|u| {
            u.segments
                .iter()
                .map(|s| &*s.text)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn s10_ch4_find_flow_never_leaks_canary_through_speech_index_history_or_logs() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = S10Capture {
        events: Arc::clone(&events),
    };
    let mut said_all: Vec<String> = Vec::new();
    tracing::subscriber::with_default(capture, || {
        let mut r = rig_with(s10_canary_page());
        let _ = r.focus(1001);

        // Open find, type a query that only the secret field and the X-11 line match, submit.
        let fx = r.key(CoreCmd::BrowseFind);
        said_all.extend(spoken(&fx));
        for c in "s10-canary".chars() {
            let fx = r.entry(c);
            said_all.extend(spoken(&fx));
        }
        let fx = r.reserved(ReservedKey::Accept);
        said_all.extend(spoken(&fx));
        assert!(
            spoken(&fx).iter().any(|s| s.contains("no matches")),
            "secret query must answer no matches: {:?}",
            spoken(&fx)
        );

        // The cached document index masks the secret field and drops the X-11 lines.
        let rev = r
            .docs
            .get(DocId(1))
            .expect("doc")
            .read
            .with(|d| d.revision());
        let idx = r
            .reader
            .find
            .cached_doc(DocId(1), rev)
            .expect("cold document find index is cached");
        let folded = idx.folded().to_lowercase();
        for needle in [
            S10_CANARY.to_lowercase(),
            S10_SECRET_TOKEN.to_lowercase(),
            "password: s10-canary".to_owned(),
        ] {
            assert!(
                !folded.contains(&needle),
                "canary material {needle:?} leaked into the folded index: {folded:?}"
            );
        }

        // Ordinary text before the secret lines is still searchable; a match speaks the line,
        // never the canary.
        let fx = r.find_query("needle");
        said_all.extend(spoken(&fx));
        let said = spoken(&fx).join(" | ");
        assert!(said.contains("needle visible line"), "{said}");
        assert!(!said.to_lowercase().contains("s10-canary"), "{said}");

        // Speech history (chooser list) and find history carry no canary.
        let hist = s10_history_text(&r);
        assert!(
            !hist.to_lowercase().contains("s10-canary"),
            "speech history leaked the canary: {hist:?}"
        );
        let find_hist = r.reader.find_history.join(" | ").to_lowercase();
        assert!(
            !find_hist.contains(&S10_CANARY.to_lowercase()),
            "find history leaked the full canary: {find_hist:?}"
        );

        // Chooser filter typed with the canary is silent and logged without it.
        let _ = r.key(CoreCmd::InputCommandList);
        for c in S10_CANARY.chars() {
            let fx = r.entry(c);
            said_all.extend(spoken(&fx));
        }
        let _ = r.reserved(ReservedKey::Cancel);
    });
    let captured_events = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .len();

    let said = said_all.join(" | ").to_lowercase();
    assert!(
        !said.contains(&S10_CANARY.to_lowercase()),
        "canary spoken: {said}"
    );
    assert!(
        !said.contains(&S10_SECRET_TOKEN.to_lowercase()),
        "secret token spoken: {said}"
    );
    let captured = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let offenders: Vec<&String> = captured
        .iter()
        .filter(|e| {
            let l = e.to_lowercase();
            l.contains(&S10_CANARY.to_lowercase()) || l.contains(&S10_SECRET_TOKEN.to_lowercase())
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "canary appeared in {} log events: {offenders:?}",
        offenders.len()
    );
    println!(
        "S10|CH4_FIND_FLOW|PASS|0 canary in speech, index, speech history, find history and logs; captured_events={captured_events}"
    );
}

#[test]
fn s10_ch4_find_terminal_x11_lines_and_secret_hold_are_unsearchable() {
    use crate::find::{FindDir, FindOutcome};
    use crate::review::terminal::held_model;
    use gorca_text::fold::fold_search;
    use std::sync::atomic::AtomicU64;

    let node = NodeKey {
        app: app(),
        local: LocalId(1),
    };
    let text = format!(
        "visible alpha\nPassword: {S10_CANARY}\ncanary next\nordinary line\ntail visible"
    );
    let model = held_model(node.app, node, &text, Instant::now());
    let cancel = AtomicU64::new(0);

    // X-11: the prompt line and the next 3 lines are dropped; the visible line before stays.
    let idx = crate::find::build_review_index(&model, false, &cancel, 0).expect("review index");
    let folded = idx.folded().to_lowercase();
    assert!(
        !folded.contains(&S10_CANARY.to_lowercase()),
        "canary in terminal find index: {folded:?}"
    );
    let q = fold_search("s10-canary");
    assert_eq!(
        idx.search_folded(&q, 0, FindDir::Forward, false, true, &cancel, 0)
            .expect("search"),
        FindOutcome::NoMatches,
        "X-11 terminal line must not match"
    );
    let qv = fold_search("visible");
    assert!(
        matches!(
            idx.search_folded(&qv, 0, FindDir::Forward, false, true, &cancel, 0)
                .expect("search"),
            FindOutcome::Found { .. }
        ),
        "text before the prompt stays searchable"
    );

    // The fail-closed terminal secret hold hides the whole terminal surface.
    let hold = crate::find::build_review_index(&model, true, &cancel, 0).expect("hold index");
    assert!(
        !hold.folded().to_lowercase().contains("visible"),
        "secret hold must hide every terminal line: {:?}",
        hold.folded()
    );
    assert_eq!(
        hold.search_folded(&qv, 0, FindDir::Forward, false, true, &cancel, 0)
            .expect("search"),
        FindOutcome::NoMatches
    );
    println!(
        "S10|CH4_FIND_X11_TERMINAL|PASS|0 canary in terminal review index; X-11 lines and secret hold unsearchable"
    );
}

#[test]
fn s10_private_session_isolation_holds_when_required() {
    if std::env::var("S10_REQUIRE_PRIVATE").ok().as_deref() != Some("1") {
        println!("S10|PRIVATE_SESSION|SKIP|S10_REQUIRE_PRIVATE not set");
        return;
    }
    assert_eq!(
        std::env::var("GORCA_PRIVATE_SESSION").ok().as_deref(),
        Some("1"),
        "tests must run under tools/private-session.sh"
    );
    let harness = std::env::var("GORCA_HARNESS_DIR").expect("GORCA_HARNESS_DIR");
    let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
    let a11y = std::env::var("AT_SPI_BUS_ADDRESS").unwrap_or_default();
    assert!(
        harness.contains("/gorca-h."),
        "harness dir not private: {harness}"
    );
    assert!(bus.contains("/gorca-h."), "session bus not private: {bus}");
    assert!(a11y.contains("/gorca-h."), "a11y bus not private: {a11y}");
    assert!(
        std::env::var("DISPLAY").is_err(),
        "DISPLAY must not be set in the headless session"
    );
    println!("S10|PRIVATE_SESSION|PASS|harness={harness} bus={bus}");
}
