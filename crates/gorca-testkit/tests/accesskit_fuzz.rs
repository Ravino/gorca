// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic AccessKit GAK1 fuzz target (M19-8, ADR-0014 section 12/13.1).
//!
//! The repository has no `cargo-fuzz` binary in the project toolchain and its existing fuzz
//! suites (`gorca-ext-host/tests/fuzz.rs`, `ext-vte/tests/fuzz.rs`) are seeded deterministic
//! tests. This target follows that pattern with bounded memory and iterations:
//! 10 000 mutated GAK1 frames (header + Hello/Update/Close JSON and the testkit Action decode)
//! plus 1 000 structured invalid trees applied to `TreeState`; `GORCA_AK_FUZZ_SECS` extends the
//! frame loop to a fixed time budget, and `GORCA_AK_FUZZ_RESULT` writes a JSON artifact.
//!
//! A panic or abort is a failure: the seed and mutated bytes are saved under
//! `GORCA_AK_FUZZ_CRASH_DIR` (or the current directory) and never deleted by the test.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gorca_connector_accesskit::ActionFrame;
use gorca_connector_accesskit::protocol::{
    FrameKind, decode_close, decode_header, decode_hello, decode_update, encode_action_frame,
};
use gorca_sem_accesskit::{
    Limits, NodeId, NodeUpdate, SessionDecision, SessionGuard, TreeId, TreeInfo, TreeState,
    TreeUpdate,
};
use gorca_testkit::accesskit::{self, MalformedFrames};
use serde_json::json;

const HEADER_LEN: usize = 12;
const MAX_INPUT: usize = 4096;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            usize::try_from(self.next() % (n as u64)).unwrap_or(0)
        }
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.next() & 0xff).unwrap_or(0)
    }
}

#[derive(Default)]
struct Counts {
    frames: u64,
    random_frames: u64,
    header_ok: u64,
    header_err: u64,
    hello_ok: u64,
    hello_err: u64,
    close_ok: u64,
    close_err: u64,
    update_ok: u64,
    update_err: u64,
    testkit_frames_ok: u64,
    testkit_frames_err: u64,
    action_frames_ok: u64,
    trees_invalid: u64,
    trees_rejected: u64,
    trees_accepted: u64,
    guard_sequences: u64,
    sessions_after_three_invalid: u64,
}

fn mutate(seed: &[u8], rng: &mut Rng, max_len: usize) -> Vec<u8> {
    let mut out = seed.to_vec();
    let ops = 1 + rng.below(5);
    for _ in 0..ops {
        match rng.below(10) {
            0 if !out.is_empty() => {
                let idx = rng.below(out.len());
                let bit = rng.below(8);
                out[idx] ^= 1 << bit;
            }
            1 if !out.is_empty() => {
                let idx = rng.below(out.len());
                out[idx] = rng.byte();
            }
            2 => {
                let len = rng.below(out.len() + 1);
                out.truncate(len);
            }
            3 => {
                let n = rng.below(16);
                for _ in 0..n {
                    if out.len() < max_len {
                        out.push(rng.byte());
                    }
                }
            }
            4 if out.len() >= 2 => {
                let start = rng.below(out.len() - 1);
                let len = 1 + rng.below((out.len() - start).min(64));
                out.drain(start..start + len);
            }
            5 if !out.is_empty() => {
                let start = rng.below(out.len());
                let len = 1 + rng.below((out.len() - start).min(64));
                let chunk: Vec<u8> = out[start..start + len].to_vec();
                let at = rng.below(out.len() + 1);
                if out.len() + chunk.len() <= max_len {
                    out.splice(at..at, chunk);
                }
            }
            6 if out.len() >= HEADER_LEN => {
                let idx = 4 + rng.below(HEADER_LEN - 4);
                out[idx] = rng.byte();
            }
            7 => {
                const TOKENS: &[&[u8]] = &[
                    b"null",
                    b"true",
                    b"false",
                    b"{}",
                    b"[]",
                    b"\"x\"",
                    b"-1",
                    b"1e999",
                    b"NaN",
                    b"\xF0\x9F\x92\xA9",
                    b"\x00",
                    b"\"role\":\"text_run\"",
                ];
                let tok = TOKENS[rng.below(TOKENS.len())];
                let at = rng.below(out.len() + 1);
                if out.len() + tok.len() <= max_len {
                    out.splice(at..at, tok.iter().copied());
                }
            }
            8 => {
                let len = rng.below(64);
                out.clear();
                for _ in 0..len {
                    out.push(rng.byte());
                }
            }
            _ => {
                let len = rng.below(out.len().min(64) + 1);
                if len > 0 {
                    let start = rng.below(out.len() - len + 1);
                    for b in &mut out[start..start + len] {
                        *b = b.wrapping_add(1);
                    }
                }
            }
        }
        out.truncate(max_len);
    }
    out
}

fn seeds() -> Vec<Vec<u8>> {
    let action = ActionFrame {
        tree: 1,
        node: 8,
        action: "click".to_owned(),
        text: Some("x".to_owned()),
        range: Some((0, 1)),
    };
    vec![
        accesskit::encode_hello(Some("Fuzz"), Some("gtk4")),
        accesskit::encode_update(&accesskit::form_update(Some(8))),
        accesskit::encode_update(&accesskit::form_focus_update(Some(8), 9)),
        accesskit::encode_update(&accesskit::form_label_update("Storm", None)),
        accesskit::encode_update(&accesskit::password_update(
            accesskit::CANARY_PASSWORD_LABEL,
            accesskit::CANARY_PASSWORD,
            Some(2),
        )),
        accesskit::encode_update(&accesskit::sensitive_update(
            accesskit::CANARY_SENSITIVE_LABEL,
        )),
        accesskit::encode_update(&accesskit::web_update(accesskit::CANARY_WEB_APP)),
        accesskit::encode_close(Some("done")),
        accesskit::encode_frame(accesskit::FrameKind::Hello, b"{}"),
        accesskit::encode_frame(accesskit::FrameKind::Close, b"not json"),
        accesskit::encode_frame(accesskit::FrameKind::Update, b"not json"),
        MalformedFrames::bad_magic(),
        MalformedFrames::bad_version(),
        MalformedFrames::unknown_kind(),
        MalformedFrames::bad_flags(),
        MalformedFrames::oversize(),
        MalformedFrames::truncated(),
        MalformedFrames::unsupported_protocol(),
        MalformedFrames::unknown_update_field(),
        encode_action_frame(&action).unwrap_or_default(),
    ]
}

fn crash_artifact_dir() -> PathBuf {
    std::env::var_os("GORCA_AK_FUZZ_CRASH_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            PathBuf::from,
        )
}

fn save_crash(seed: u64, iteration: u64, input: &[u8]) {
    let dir = crash_artifact_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut base = dir.join(format!("accesskit-fuzz-crash-seed{seed}-iter{iteration}"));
    for i in 0..1000 {
        let cand = if i == 0 {
            base.clone()
        } else {
            PathBuf::from(format!("{}.{i}", base.display()))
        };
        if std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(cand.with_extension("json"))
            .is_ok()
        {
            let input_hex = input.iter().fold(
                String::with_capacity(input.len().saturating_mul(2)),
                |mut out, b| {
                    use std::fmt::Write as _;
                    let _ = write!(out, "{b:02x}");
                    out
                },
            );
            let meta = json!({
                "schema": 1,
                "kind": "gorca-accesskit-fuzz-crash",
                "seed": seed,
                "iteration": iteration,
                "input_len": input.len(),
                "input_hex": input_hex,
            });
            let _ = std::fs::write(cand.with_extension("json"), meta.to_string());
            let _ = std::fs::write(cand.with_extension("bin"), input);
            break;
        }
        base = PathBuf::from(format!("{}.x", base.display()));
    }
}

fn frame_case(frame: &[u8], state: &mut TreeState, limits: &Limits, counts: &mut Counts) {
    if let Some((decoded, _used)) = accesskit::decode_frame(frame) {
        counts.testkit_frames_ok += 1;
        if decoded.kind == accesskit::FrameKind::Action {
            // Testkit producer decoder accepts any syntactically valid JSON payload;
            // strict Action decoding belongs to the producer side. Never panic on mutations.
            counts.action_frames_ok += 1;
        }
    } else {
        counts.testkit_frames_err += 1;
    }
    if frame.len() < HEADER_LEN {
        counts.header_err += 1;
        return;
    }
    let mut hdr = [0u8; HEADER_LEN];
    hdr.copy_from_slice(&frame[..HEADER_LEN]);
    let Ok(header) = decode_header(&hdr, limits) else {
        counts.header_err += 1;
        return;
    };
    counts.header_ok += 1;
    let available = frame.len() - HEADER_LEN;
    let end = HEADER_LEN + header.len.min(available);
    let payload = &frame[HEADER_LEN..end];
    match header.kind {
        FrameKind::Hello => match decode_hello(payload) {
            Ok(_) => counts.hello_ok += 1,
            Err(_) => counts.hello_err += 1,
        },
        FrameKind::Close => match decode_close(payload) {
            Ok(_) => counts.close_ok += 1,
            Err(_) => counts.close_err += 1,
        },
        FrameKind::Update => match decode_update(payload, limits) {
            Ok(update) => {
                counts.update_ok += 1;
                let _ = state.apply(&update, limits);
            }
            Err(_) => counts.update_err += 1,
        },
        FrameKind::Action => {
            // Action JSON is decoded by the producer side (`accesskit::decode_frame` above);
            // the connector only encodes it.
        }
    }
}

fn tree_info(id: u64, root: u64, full: bool, scale: Option<f64>) -> TreeInfo {
    TreeInfo {
        id: TreeId(id),
        root: NodeId(root),
        app_name: Some("Fuzz".to_owned()),
        toolkit: Some("gtk4".to_owned()),
        window: None,
        scale,
        full,
    }
}

fn node(id: u64, role: &str, children: &[u64]) -> NodeUpdate {
    let mut n = NodeUpdate::new(NodeId(id), role);
    n.children = children.iter().copied().map(NodeId).collect();
    n
}

fn invalid_tree_case(index: u64, state: &mut TreeState, default: &Limits) -> bool {
    let mut limits = default.clone();
    let update = match index % 12 {
        0 => {
            let root = node(1, "window", &[2]);
            let mut a = node(2, "button", &[]);
            a.label = Some("A".to_owned());
            let mut b = node(2, "button", &[]);
            b.label = Some("B".to_owned());
            TreeUpdate::new(Some(tree_info(1, 1, true, None)), vec![root, a, b])
        }
        1 => {
            let root = node(1, "window", &[2, 99]);
            TreeUpdate::new(
                Some(tree_info(1, 1, true, None)),
                vec![root, node(2, "button", &[])],
            )
        }
        2 => TreeUpdate::new(
            Some(tree_info(1, 1, true, None)),
            vec![node(1, "window", &[1])],
        ),
        3 => {
            let root = node(1, "window", &[2]);
            let mid = node(2, "panel", &[3]);
            let low = node(3, "panel", &[2]);
            TreeUpdate::new(Some(tree_info(1, 1, true, None)), vec![root, mid, low])
        }
        4 => TreeUpdate::new(
            Some(tree_info(1, 9, true, None)),
            vec![node(1, "window", &[])],
        ),
        5 => {
            let mut u = TreeUpdate::new(
                Some(tree_info(1, 1, true, None)),
                vec![node(1, "window", &[2]), node(2, "button", &[])],
            );
            u.focus = Some(NodeId(7));
            u
        }
        6 => TreeUpdate::new(
            Some(tree_info(1, 1, true, Some(0.0))),
            vec![node(1, "window", &[])],
        ),
        7 => TreeUpdate::new(
            Some(tree_info(0, 1, true, None)),
            vec![node(1, "window", &[])],
        ),
        8 => {
            let mut u = TreeUpdate::new(
                Some(tree_info(1, 1, true, None)),
                vec![node(1, "window", &[2]), node(2, "button", &[])],
            );
            u.removed = vec![NodeId(2)];
            u
        }
        9 => TreeUpdate::new(
            Some(tree_info(1, 1, true, None)),
            vec![node(1, "window", &[2]), node(2, "text_run", &[])],
        ),
        10 => {
            limits.max_update_nodes = 2;
            TreeUpdate::new(
                Some(tree_info(1, 1, true, None)),
                vec![
                    node(1, "window", &[2, 3]),
                    node(2, "button", &[]),
                    node(3, "button", &[]),
                ],
            )
        }
        _ => {
            limits.max_depth = 2;
            TreeUpdate::new(
                Some(tree_info(1, 1, true, None)),
                vec![
                    node(1, "window", &[2]),
                    node(2, "panel", &[3]),
                    node(3, "panel", &[4]),
                    node(4, "button", &[]),
                ],
            )
        }
    };
    state.apply(&update, &limits).is_err()
}

fn write_artifact(
    counts: &Counts,
    seed: u64,
    elapsed: Duration,
    target_frames: u64,
    time_budget: u64,
) {
    let payload = json!({
        "schema": 1,
        "kind": "gorca-accesskit-fuzz",
        "generated_utc": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        "seed": seed,
        "target_frames": target_frames,
        "trees_target": 1000,
        "time_budget_secs": time_budget,
        "frames": counts.frames,
        "random_frames": counts.random_frames,
        "header_ok": counts.header_ok,
        "header_err": counts.header_err,
        "hello_ok": counts.hello_ok,
        "hello_err": counts.hello_err,
        "close_ok": counts.close_ok,
        "close_err": counts.close_err,
        "update_ok": counts.update_ok,
        "update_err": counts.update_err,
        "testkit_frames_ok": counts.testkit_frames_ok,
        "testkit_frames_err": counts.testkit_frames_err,
        "action_frames_ok": counts.action_frames_ok,
        "invalid_trees": counts.trees_invalid,
        "invalid_trees_rejected": counts.trees_rejected,
        "invalid_trees_accepted": counts.trees_accepted,
        "guard_sequences": counts.guard_sequences,
        "sessions_after_three_invalid": counts.sessions_after_three_invalid,
        "panics": 0,
        "crashes": 0,
        "elapsed_ms": u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        "max_input_bytes": MAX_INPUT,
    });
    let line = format!(
        "M19-8 fuzz seed={seed} frames={} trees={}/rejected={} update_ok={} testkit_ok={} action_ok={} elapsed={}ms panics=0",
        counts.frames,
        counts.trees_invalid,
        counts.trees_rejected,
        counts.update_ok,
        counts.testkit_frames_ok,
        counts.action_frames_ok,
        elapsed.as_millis()
    );
    eprintln!("{line}");
    let Ok(path) = std::env::var("GORCA_AK_FUZZ_RESULT") else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let path = PathBuf::from(path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = path.clone();
    for i in 0..1000 {
        if i > 0 {
            out = PathBuf::from(format!("{}.{i}", path.display()));
        }
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&out)
        {
            Ok(mut file) => {
                let _ = file.write_all(payload.to_string().as_bytes());
                let _ = file.write_all(b"\n");
                eprintln!("M19-8 fuzz_result={}", out.display());
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return,
        }
    }
}

#[test]
fn fuzz_gak1_decoder_and_tree_state() {
    let seed = std::env::var("GORCA_AK_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_0a11_0000_0001u64);
    let target_frames = std::env::var("GORCA_AK_FUZZ_FRAMES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000u64);
    let time_budget: u64 = std::env::var("GORCA_AK_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let limits = Limits::default();
    let corpus = seeds();
    let mut rng = Rng::new(seed);
    let mut counts = Counts::default();
    let start = Instant::now();
    let deadline = if time_budget > 0 {
        Some(start + Duration::from_secs(time_budget))
    } else {
        None
    };
    let mut state = TreeState::new();
    // Check the unmutated seed corpus first (covers valid Hello/Update/Close/Action paths).
    for seed_frame in &corpus {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            frame_case(seed_frame, &mut state, &limits, &mut counts);
        }));
        if outcome.is_err() {
            save_crash(seed, 0, seed_frame);
            panic!("AccessKit fuzz panic on seed corpus");
        }
    }
    let mut i = 0u64;
    loop {
        let within_frames = i < target_frames;
        let within_time = deadline.is_some_and(|d| Instant::now() < d);
        if !within_frames && !within_time {
            break;
        }
        if !within_frames {
            // Time-budget extension uses further deterministic iterations.
            i = i.max(target_frames);
        }
        let base = &corpus[rng.below(corpus.len())];
        let mutated = if i.is_multiple_of(7) {
            let len = rng.below(128);
            let mut raw = vec![0u8; len];
            for b in &mut raw {
                *b = rng.byte();
            }
            raw
        } else {
            mutate(base, &mut rng, MAX_INPUT)
        };
        if i.is_multiple_of(512) {
            state = TreeState::new();
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            frame_case(&mutated, &mut state, &limits, &mut counts);
        }));
        if outcome.is_err() {
            save_crash(seed, i, &mutated);
            panic!("AccessKit fuzz panic at seed {seed} iteration {i}; input saved");
        }
        counts.frames += 1;
        if i.is_multiple_of(7) {
            counts.random_frames += 1;
        }
        i += 1;
    }
    // 1000 structured invalid trees (V-1..V-11), and the V-10 three-invalid session close.
    let mut trees = TreeState::new();
    for n in 0..1000u64 {
        counts.trees_invalid += 1;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            invalid_tree_case(n, &mut trees, &limits)
        }));
        if let Ok(rejected) = outcome {
            if rejected {
                counts.trees_rejected += 1;
            } else {
                counts.trees_accepted += 1;
            }
        } else {
            save_crash(seed, counts.frames + n, &n.to_le_bytes());
            panic!("AccessKit invalid-tree fuzz panic at case {n}");
        }
    }
    for n in 0..100u64 {
        counts.guard_sequences += 1;
        let mut guard = SessionGuard::new();
        let bad = TreeUpdate::new(
            Some(tree_info(1, 9, true, None)),
            vec![node(1, "window", &[])],
        );
        if guard.on_error(&bad) != SessionDecision::DropResync
            || guard.on_error(&bad) != SessionDecision::DropResync
        {
            panic!("guard sequence {n}: two invalid frames must not close");
        }
        if guard.on_error(&bad) == SessionDecision::Close && guard.is_closed() {
            counts.sessions_after_three_invalid += 1;
        } else {
            panic!("guard sequence {n}: third invalid frame must close");
        }
    }
    let elapsed = start.elapsed();
    write_artifact(&counts, seed, elapsed, target_frames, time_budget);
    assert_eq!(counts.trees_invalid, 1000);
    assert_eq!(
        counts.trees_rejected, 1000,
        "all generated invalid trees must be rejected"
    );
    assert_eq!(counts.trees_accepted, 0);
    assert_eq!(counts.sessions_after_three_invalid, 100);
    assert!(counts.header_ok > 0 && counts.header_err > 0);
    assert!(counts.hello_ok > 0 && counts.hello_err > 0);
    assert!(counts.close_ok > 0 && counts.close_err > 0);
    assert!(counts.update_ok > 0 && counts.update_err > 0);
    assert!(counts.testkit_frames_ok > 0 && counts.testkit_frames_err > 0);
    assert!(counts.action_frames_ok > 0);
    assert!(counts.frames >= target_frames);
    if let Some(d) = deadline {
        assert!(elapsed >= d.saturating_duration_since(start));
    }
}
