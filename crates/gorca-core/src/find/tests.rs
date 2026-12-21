#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gorca_doc::web::{DocOp, NodeData, NodeFlags, NodeSpec, SubtreeSpec, WebDoc};
use gorca_model::sem::{SemEntry, SemFlags, SemRole};

use super::review::build_review_index;
use super::*;
use crate::review::terminal::held_model;
use gorca_model::{AppId, ConnectorId, DocId, LocalId, NodeKey};
use std::time::Instant;

fn doc_of(children: Vec<SubtreeSpec>) -> WebDoc {
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), children);
    let mut d = WebDoc::new(7);
    assert!(
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .is_ok()
    );
    d
}

fn para(text: &str) -> SubtreeSpec {
    SubtreeSpec::with_children(
        NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE),
        vec![SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text(text),
        )],
    )
}

fn idx(d: &WebDoc) -> FindIndex {
    build_doc_index(d, &AtomicU64::new(0), 0).expect("index")
}

#[test]
fn fold_rules_are_shared_and_case_map_back_to_doc_offsets() {
    let d = doc_of(vec![
        para("Hello Ёлка world"),
        para("Straße É \u{65}\u{301}"),
    ]);
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    let origin = index.orig_at(0).unwrap_or(0);
    // "елка" matches Ёлка in the folded text and maps back to the original `Ё` offset.
    let out = index
        .search_folded("елка", origin, FindDir::Forward, false, true, &cancel, 0)
        .expect("search");
    let FindOutcome::Found { orig, .. } = out else {
        panic!("no match: {out:?}");
    };
    let text = d.text_in(orig, orig + 1);
    assert_eq!(text, "Ё", "mapped back to the original scalar");
    for (query, needle) in [
        ("STRASSE", "S"),
        ("é", "É"),
        ("e\u{301}", "É"),
        ("ЁЛКА", "Ё"),
    ] {
        let out = index
            .search_folded(
                &fold_search(query),
                0,
                FindDir::Forward,
                false,
                true,
                &cancel,
                0,
            )
            .expect("search");
        let FindOutcome::Found { orig, .. } = out else {
            panic!("{query} did not match");
        };
        let got = d.text_in(orig, orig + 1);
        assert_eq!(got, needle, "query {query} at {orig}");
    }
}

#[test]
fn wrap_cases_origin_single_zero_and_after_wrap() {
    // Three matches: offsets 1, 11 and 21 in "a x\n a x\n a x"? Use simple words separated by
    // newlines so offsets are easy to reason about.
    let d = doc_of(vec![
        para("one match"),
        para("two match"),
        para("three match"),
    ]);
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    let matches: Vec<u32> = (0..index.folded().len())
        .filter_map(|i| {
            if index.folded()[i..].starts_with("match") {
                index.orig_at(i)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(matches.len(), 3);
    let (m0, m1, m2) = (matches[0], matches[1], matches[2]);

    // Zero matches.
    assert_eq!(
        index
            .search_folded("zzz", 0, FindDir::Forward, false, true, &cancel, 0)
            .unwrap(),
        FindOutcome::NoMatches
    );
    // At origin (first find includes it); repeat excludes it and finds the next.
    let out = index
        .search_folded("match", m0, FindDir::Forward, false, true, &cancel, 0)
        .unwrap();
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: m0,
            wrapped: false,
            ordinal: 1,
            total: Some(3),
        }
    );
    let out = index
        .search_folded("match", m0, FindDir::Forward, true, true, &cancel, 0)
        .unwrap();
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: m1,
            wrapped: false,
            ordinal: 2,
            total: Some(3),
        }
    );
    // From the last match repeat wraps once to the first.
    let out = index
        .search_folded("match", m2, FindDir::Forward, true, true, &cancel, 0)
        .unwrap();
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: m0,
            wrapped: true,
            ordinal: 1,
            total: Some(3),
        }
    );
    // Backward from the first match wraps to the last.
    let out = index
        .search_folded("match", m0, FindDir::Backward, true, true, &cancel, 0)
        .unwrap();
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: m2,
            wrapped: true,
            ordinal: 3,
            total: Some(3),
        }
    );
    // Backward from the last match finds the middle before it, not wrapped.
    let out = index
        .search_folded("match", m2, FindDir::Backward, true, true, &cancel, 0)
        .unwrap();
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: m1,
            wrapped: false,
            ordinal: 2,
            total: Some(3),
        }
    );

    // Single match: first find returns it; a repeat does not wrap onto itself.
    let d = doc_of(vec![para("only once")]);
    let index = idx(&d);
    let out = index
        .search_folded("once", 0, FindDir::Forward, false, true, &cancel, 0)
        .unwrap();
    let FindOutcome::Found { orig, .. } = out else {
        panic!("single match expected");
    };
    assert_eq!(
        index
            .search_folded("once", orig, FindDir::Forward, true, true, &cancel, 0)
            .unwrap(),
        FindOutcome::NoMatches
    );
    assert_eq!(
        index
            .search_folded("once", orig, FindDir::Backward, true, true, &cancel, 0)
            .unwrap(),
        FindOutcome::NoMatches
    );
}

#[test]
fn want_count_off_omits_the_total_and_stops_early() {
    let d = doc_of(vec![para("alpha beta alpha gamma alpha")]);
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    let second = index
        .search_folded("alpha", 1, FindDir::Forward, false, true, &cancel, 0)
        .unwrap();
    let FindOutcome::Found {
        orig: second_orig, ..
    } = second
    else {
        panic!("second alpha expected");
    };
    let out = index
        .search_folded("alpha", 0, FindDir::Forward, true, false, &cancel, 0)
        .unwrap();
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: second_orig,
            wrapped: false,
            ordinal: 0,
            total: None,
        }
    );
}

#[test]
fn a_stale_generation_cancels_a_search() {
    let d = doc_of(vec![para("alpha beta alpha")]);
    let index = idx(&d);
    let cancel = AtomicU64::new(5);
    assert!(
        index
            .search_folded("alpha", 0, FindDir::Forward, false, true, &cancel, 4)
            .is_none()
    );
    cancel.store(4, Ordering::Relaxed);
    assert!(
        index
            .search_folded("alpha", 0, FindDir::Forward, false, true, &cancel, 4)
            .is_some()
    );
}

// ---- secrets -------------------------------------------------------------------------------

fn secret_doc() -> WebDoc {
    let mut e = SemEntry::default();
    e.sem.role = SemRole::TextBox;
    e.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    e.name = Some(Arc::from("Password"));
    let data = NodeData {
        value: Some(gorca_model::Value::Text(Arc::from("hunter2"))),
        sem: Some(Arc::new(e)),
        ..NodeData::default()
    };
    let blk = NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE;
    let field = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::TextBox)
            .name("Password")
            .data(Arc::new(data)),
        vec![SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text("hunter2"),
        )],
    );
    let p = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::Paragraph).flags(blk),
        vec![
            SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text("pre ")),
            field,
            SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text(" post canary")),
        ],
    );
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), vec![p]);
    let mut d = WebDoc::new(3);
    assert!(
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .is_ok()
    );
    d
}

#[test]
fn secret_field_canary_is_not_searchable_and_cannot_be_crossed() {
    let d = secret_doc();
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    for query in ["hunter2", "hunter", "pass", "pre  post", "pre post"] {
        assert_eq!(
            index
                .search_folded(
                    &fold_search(query),
                    0,
                    FindDir::Forward,
                    false,
                    true,
                    &cancel,
                    0
                )
                .unwrap(),
            FindOutcome::NoMatches,
            "query {query} must not match a secret field"
        );
    }
    // Ordinary text on the same line stays searchable and maps back to its doc offset.
    let out = index
        .search_folded("canary", 0, FindDir::Forward, false, true, &cancel, 0)
        .unwrap();
    let FindOutcome::Found { orig, .. } = out else {
        panic!("visible text must match");
    };
    assert_eq!(d.text_in(orig, orig + 6), "canary");
}

#[test]
fn obvious_secret_lines_are_dropped_from_doc_and_review_surfaces() {
    let d = doc_of(vec![
        para("visible line"),
        para("Password: canary-secret"),
        para("after prompt line"),
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("token = ghp_1234567890abcdef"),
            )],
        ),
    ]);
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    for query in ["canary", "ghp_", "1234567890"] {
        assert_eq!(
            index
                .search_folded(query, 0, FindDir::Forward, false, true, &cancel, 0)
                .unwrap(),
            FindOutcome::NoMatches,
            "{query}"
        );
    }
    assert!(matches!(
        index
            .search_folded("visible", 0, FindDir::Forward, false, true, &cancel, 0)
            .unwrap(),
        FindOutcome::Found { .. }
    ));

    // Terminal review surface: password prompt and the next 3 lines are dropped, normal lines stay.
    let node = NodeKey {
        app: AppId {
            connector: ConnectorId(1),
            serial: 1,
        },
        local: LocalId(1),
    };
    let model = held_model(
        node.app,
        node,
        "visible alpha\nPassword: canary\ncanary secret\nordinary line\ntail visible",
        Instant::now(),
    );
    let idx = build_review_index(&model, false, &cancel, 0).unwrap();
    assert_eq!(
        idx.search_folded("canary", 0, FindDir::Forward, false, true, &cancel, 0)
            .unwrap(),
        FindOutcome::NoMatches
    );
    // Line 3 ("ordinary line") and line 4 ("tail visible") are the 3rd/4th lines after the prompt?
    // The prompt is line 1; lines 2, 3, 4 are dropped (next 3), so ordinary line is dropped too
    // and line 4 is the last dropped one.
    assert!(matches!(
        idx.search_folded("visible", 0, FindDir::Forward, false, true, &cancel, 0)
            .unwrap(),
        FindOutcome::Found { .. }
    ));
    let idx_all = build_review_index(&model, true, &cancel, 0).unwrap();
    assert_eq!(
        idx_all
            .search_folded("visible", 0, FindDir::Forward, false, true, &cancel, 0)
            .unwrap(),
        FindOutcome::NoMatches,
        "secret hold hides the whole terminal surface"
    );
}

#[test]
fn line_starts_and_truncation_are_reported() {
    let long = "x ".repeat(MAX_INDEX_SCALARS / 2 + 16);
    let d = doc_of(vec![para(&long)]);
    let index = idx(&d);
    assert!(index.is_truncated());
    assert_eq!(index.folded_scalars(), MAX_INDEX_SCALARS);
    let cancel = AtomicU64::new(0);
    // The total is unknown on a truncated index.
    let out = index
        .search_folded("x", 0, FindDir::Forward, false, true, &cancel, 0)
        .unwrap();
    assert!(
        matches!(out, FindOutcome::Found { total: None, .. }),
        "{out:?}"
    );
}

#[test]
fn cached_review_index_is_separated_by_the_terminal_secret_hold() {
    let model = crate::review::cursor::ModelId(7);
    let idx = Arc::new(FindIndex::from_review_parts(
        gorca_text::fold::FoldedText::new(),
        vec![0],
        vec![0],
        vec![0],
        false,
    ));
    let mut state = FindState::new();
    state.store_review(model, false, Arc::clone(&idx));
    assert!(state.cached_review(model, false).is_some());
    assert!(
        state.cached_review(model, true).is_none(),
        "a hold-off index must never serve while the hold is on"
    );
    state.store_review(model, true, Arc::clone(&idx));
    assert!(state.cached_review(model, true).is_some());
    assert!(
        state.cached_review(model, false).is_none(),
        "a hold index must be rebuilt once the hold clears"
    );
}

// ---- Block 8 regression tests ---------------------------------------------------------------

#[test]
fn backward_search_with_skip_origin_false_prefers_the_origin_match() {
    // Flat text starts at offset 0: "alpha beta alpha", matches at 0 and 11.
    let d = doc_of(vec![SubtreeSpec::leaf(
        NodeSpec::new(SemRole::StaticText).text("alpha beta alpha"),
    )]);
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    let out = index
        .search_folded("alpha", 0, FindDir::Backward, false, true, &cancel, 0)
        .expect("search");
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: 0,
            wrapped: false,
            ordinal: 1,
            total: Some(2),
        },
        "backward with skip_origin=false returns the match at the origin, not a wrapped one"
    );
    let out = index
        .search_folded("alpha", 0, FindDir::Backward, true, true, &cancel, 0)
        .expect("search");
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: 11,
            wrapped: true,
            ordinal: 2,
            total: Some(2),
        },
        "skip_origin=true still skips the exact origin"
    );
    // A backward search from between matches with a match at origin returns origin first.
    let out = index
        .search_folded("alpha", 11, FindDir::Backward, false, true, &cancel, 0)
        .expect("search");
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: 11,
            wrapped: false,
            ordinal: 2,
            total: Some(2),
        }
    );
    // From after both matches, the nearest match before the origin wins, not the origin case.
    let out = index
        .search_folded("alpha", 12, FindDir::Backward, false, true, &cancel, 0)
        .expect("search");
    assert_eq!(
        out,
        FindOutcome::Found {
            orig: 11,
            wrapped: false,
            ordinal: 2,
            total: Some(2),
        }
    );
}

fn deep_secret_doc(depth: usize) -> WebDoc {
    let mut e = SemEntry::default();
    e.sem.role = SemRole::PasswordBox;
    e.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    e.name = Some(Arc::from("Password"));
    let data = NodeData {
        sem: Some(Arc::new(e)),
        ..NodeData::default()
    };
    let field = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::PasswordBox)
            .name("Password")
            .data(Arc::new(data)),
        vec![SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text("deep-find-canary"),
        )],
    );
    let mut nested = field;
    for _ in 0..depth {
        nested = SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), vec![nested]);
    }
    let root = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::DocumentWeb),
        vec![nested, para("visible text")],
    );
    let mut d = WebDoc::new(17);
    assert!(
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .is_ok()
    );
    d
}

#[test]
fn deeply_nested_secret_subtrees_never_reach_find_or_speech() {
    for depth in [70usize, 512, 600] {
        let d = deep_secret_doc(depth);
        let index = idx(&d);
        let cancel = AtomicU64::new(0);
        assert_eq!(
            index
                .search_folded(
                    "deep-find-canary",
                    0,
                    FindDir::Forward,
                    false,
                    true,
                    &cancel,
                    0
                )
                .unwrap(),
            FindOutcome::NoMatches,
            "depth {depth}: secret canary must not be searchable"
        );
        let mut canary_id = None;
        let mut off = 0u32;
        for id in d.preorder() {
            if d.node(id).and_then(|v| v.text) == Some("deep-find-canary") {
                canary_id = Some((id, off));
                break;
            }
            off = off.saturating_add(d.own_len(id).unwrap_or(0));
        }
        let (id, start) = canary_id.unwrap_or_else(|| panic!("depth {depth}: canary node"));
        assert!(
            crate::speakable::secret(&d, id),
            "depth {depth}: secretness must follow the full ancestry"
        );
        let spoken = crate::speakable::text_in(&d, start, start + 16);
        assert!(
            !spoken.contains("deep-find-canary") && !spoken.contains("canary"),
            "depth {depth}: text_in leaked {spoken:?}"
        );
        assert!(spoken.chars().all(|c| c == '\u{2022}'), "{spoken:?}");
    }
}

fn x5_deep_secret_doc(depth: usize) -> WebDoc {
    let secret_data = |role: SemRole| {
        let mut e = SemEntry::default();
        e.sem.role = role;
        e.sem.flags |= SemFlags::SECRET;
        Arc::new(NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        })
    };
    let mut nested = SubtreeSpec::leaf(
        NodeSpec::new(SemRole::StaticText)
            .text("deep-x5-canary")
            .data(secret_data(SemRole::StaticText)),
    );
    for _ in 0..depth {
        nested = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Generic).data(secret_data(SemRole::Generic)),
            vec![nested],
        );
    }
    let root = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::DocumentWeb)
            .name("Vault")
            .data(secret_data(SemRole::DocumentWeb)),
        vec![nested],
    );
    let mut d = WebDoc::new(23);
    assert!(
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .is_ok()
    );
    d
}

#[test]
fn x5_deep_secret_nodes_never_reach_the_find_index_or_speech() {
    for depth in [70usize, 512] {
        let d = x5_deep_secret_doc(depth);
        let index = idx(&d);
        let cancel = AtomicU64::new(0);
        assert_eq!(
            index
                .search_folded(
                    "deep-x5-canary",
                    0,
                    FindDir::Forward,
                    false,
                    true,
                    &cancel,
                    0
                )
                .unwrap(),
            FindOutcome::NoMatches,
            "depth {depth}: X-5 canary must not be searchable"
        );
        assert!(
            !index.folded().to_lowercase().contains("canary"),
            "depth {depth}: X-5 canary leaked into the folded index"
        );
        let (id, off) = d
            .preorder()
            .find_map(|id| {
                let off = d.offset_of(id)?;
                (d.node(id).and_then(|v| v.text) == Some("deep-x5-canary")).then_some((id, off))
            })
            .expect("x5 canary node");
        assert!(crate::speakable::secret(&d, id), "depth {depth}");
        let spoken = crate::speakable::text_in(&d, off, off + 14);
        assert!(!spoken.contains("canary"), "depth {depth}: {spoken:?}");
    }
}

#[test]
fn inline_secret_prompt_keeps_x11_context_for_the_following_lines() {
    let mut e = SemEntry::default();
    e.sem.role = SemRole::PasswordBox;
    e.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    e.name = Some(Arc::from("PIN"));
    let data = NodeData {
        sem: Some(Arc::new(e)),
        ..NodeData::default()
    };
    let secret = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::PasswordBox)
            .name("PIN")
            .data(Arc::new(data)),
        vec![SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text("hunter2-secret"),
        )],
    );
    let mut children = vec![
        SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text("Enter PIN: ")),
        secret,
    ];
    for line in ["hunter2", "masked two", "masked three", "visible four"] {
        children.push(SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText)
                .flags(NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE)
                .text(line),
        ));
    }
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), children);
    let mut d = WebDoc::new(29);
    assert!(
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .is_ok()
    );
    let index = idx(&d);
    let cancel = AtomicU64::new(0);
    for query in [
        "hunter2",
        "secret",
        "PIN",
        "Enter",
        "masked two",
        "masked three",
    ] {
        assert_eq!(
            index
                .search_folded(query, 0, FindDir::Forward, false, true, &cancel, 0)
                .unwrap(),
            FindOutcome::NoMatches,
            "query {query:?} must be dropped by the inline prompt context"
        );
    }
    assert!(matches!(
        index
            .search_folded("visible four", 0, FindDir::Forward, false, true, &cancel, 0)
            .unwrap(),
        FindOutcome::Found { .. }
    ));
}

fn index_with_scalars(scalars: usize) -> FindIndex {
    let folded = gorca_text::fold::FoldedText {
        text: "a".repeat(scalars),
        orig: vec![0; scalars],
    };
    FindIndex::from_doc_parts(folded, 1, false)
}

#[test]
fn document_index_cache_is_bounded_by_count_and_scalars() {
    let mut state = FindState::new();
    for n in 1..=5u32 {
        state.store_doc(doc_id(n), u64::from(n), Arc::new(index_with_scalars(1)));
    }
    assert_eq!(state.docs.len(), 4, "at most four documents are cached");
    assert!(state.cached_doc(doc_id(1), 1).is_none());
    assert!(state.cached_doc(doc_id(5), 5).is_some());
    // Touching doc 2 makes it recent; adding doc 6 then evicts doc 3 (the oldest).
    assert!(state.cached_doc(doc_id(2), 2).is_some());
    state.store_doc(doc_id(6), 6, Arc::new(index_with_scalars(1)));
    assert_eq!(state.docs.len(), 4);
    assert!(state.docs.contains_key(&doc_id(2)));
    assert!(state.docs.contains_key(&doc_id(6)));
    assert!(!state.docs.contains_key(&doc_id(3)));

    // The scalar cap evicts older indexes even below the count cap.
    let big = MAX_CACHED_DOC_SCALARS / 2 + 1;
    let mut state = FindState::new();
    state.store_doc(doc_id(1), 1, Arc::new(index_with_scalars(big)));
    state.store_doc(doc_id(2), 2, Arc::new(index_with_scalars(big)));
    assert_eq!(state.docs.len(), 1);
    assert!(state.docs.contains_key(&doc_id(2)));
    assert!(!state.docs.contains_key(&doc_id(1)));
}

fn doc_id(n: u32) -> DocId {
    DocId(n)
}

#[test]
fn a_prompt_inside_a_pending_secret_window_renews_the_window() {
    // Line 1 (a credential-shaped line) opens a 3-line drop window. The prompt on line 2 is
    // inside it and must renew the window: prompt + next 3 lines drop, line 6 stays clean.
    let mut f = SecretLines::default();
    let lines = [
        "API_KEY=abcdef",
        "Password:",
        "hunter2",
        "continuation one",
        "continuation two",
        "continuation three",
    ];
    let flags: Vec<bool> = lines.iter().map(|l| f.is_secret(l)).collect();
    assert_eq!(flags, vec![true, true, true, true, true, false]);
}

#[test]
fn a_credential_line_inside_a_pending_secret_window_renews_the_window() {
    // A credential-shaped line on line 3 is inside the previous 3-line window; it starts its
    // own 3-line drop window for lines 4..6.
    let mut f = SecretLines::default();
    let lines = [
        "Password:",
        "hunter2",
        "token=abcdef",
        "after one",
        "after two",
        "after three",
    ];
    let flags: Vec<bool> = lines.iter().map(|l| f.is_secret(l)).collect();
    assert_eq!(flags, vec![true, true, true, true, true, true]);
}
