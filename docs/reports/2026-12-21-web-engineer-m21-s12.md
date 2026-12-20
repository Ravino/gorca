# M21 S-12 — Document review and document object navigation

Date: 2026-12-21
Owner: web-a11y-engineer
Plan: `docs/reports/2026-12-20-architect-m15-m21-plan.md` §S-12
ADR: ADR-0035 (review everywhere and graph seams), ADR-0006, ADR-0003 web mirror

## Summary

S-12 is implemented on top of S-11. Document review is a lazy line/zone model over the live
`WebDoc` through `DocRead::with`; no long-lived `Arc<WebDoc>` is held. Document object navigation
walks the fused document tree, crosses `WebJoin` between native and synthetic nodes in both
directions, and dispatches `DocAction::{Click,Focus}` through `WebEffect::Act`. `ReviewKind` now
cycles Object -> Document -> Screen using live availability; RV-3a entry/focus/caret rules, RA-1
revision re-anchoring, secret masking, and Find over Document are wired. No new user-visible
messages were needed; existing catalog ids and PresIr fields are used.

No D-Bus/AT-SPI tests were added (S-12 unit scope); private Firefox/Chromium smoke remains in S-17
per plan. No ADR or `docs/decisions.md` change was required.

## Files

New:
- `crates/gorca-core/src/review/document.rs` — lazy `DocModel`, `DocZone`/`DocLine`, per-revision
  bounded line cache (16 lines), zones with `ZoneTarget::Doc`, fused presentation wording,
  secret-safe continuation/search, RA-1 re-anchor, flat line/word/char moves, object text,
  `ReviewLines::search_surface` (`SearchRef::Doc`), 5 unit tests including R2.
- `crates/gorca-core/src/review/docwalk.rs` — document object navigation (`RNode::{Native,Doc}`),
  simple/raw classification, layout skipping, `WebJoin`/document-root boundary crossing both ways,
  focus/activation targets, `doc_for_surface`; 3 unit test groups.

Modified:
- `crates/gorca-core/src/review/mod.rs` — modules, `ReviewState::{doc,force_object}`, `forget_app`.
- `crates/gorca-core/src/review/model.rs` — removed S-11 `DocModel` stub/re-export; `SearchRef::Doc`
  reads through secret-safe `speakable::text_in`.
- `crates/gorca-core/src/review/commands.rs` — Document entry/cycle/live `kind_avail`, RV-3a,
  object navigation/actions, flat doc moves, doc notices, Find wiring, 6 integration tests.
- `crates/gorca-core/src/find/flow.rs` — Find over Document via `ReviewLines::search_surface`
  and `DocModel::pos_for_flat` landing.
- `crates/gorca-core/src/browse/{present.rs,commands.rs}` — `review_from`/`review_node_from` read
  hooks, `activation_target`/`web_set_cursor` visibility, doc notice hook.
- `xtask/strings.allow` — one non-speech entry for the `\u{FFFC}` marker literal in `document.rs`
  (same as `browse/present.rs`).

## Verification

Toolchain: `. ./env.sh`, dedicated targets `/tmp/gorca-s12-target` (debug, debuginfo off) and
`/tmp/gorca-s12-release` (release, LTO off, codegen units 16, debug off).

- **R2** (`review::document::tests::r2_document_first_line_is_fast_and_does_not_hold_a_snapshot`,
  10k-node synthetic page, 300 fresh models): debug p50 1.04 ms / p99 1.74 ms; release p50
  152.8 us / p99 211.5 us (bounds: release p50 <= 5 ms, p99 <= 15 ms; debug bounds 20/40 ms).
- **Unit/integration tests**:
  - `cargo test -p gorca-core --lib review::` — 154 passed, 0 failed, 3 ignored.
  - `cargo test -p gorca-core --lib find::` — 18 passed, 0 failed, 1 ignored.
  - `cargo test -p gorca-core --lib` — one run 1546 passed; final run after lint fixes 1545 passed,
    1 failed, 10 ignored. The failure was the unrelated, load-sensitive
    `doc_actor::fuse::tests::storm::a_streaming_leaf_costs_a_bounded_number_of_fusions`
    (`doc_actor/fuse.rs:1861`, outside S-12); rerun in isolation passed (855.7 us nested vs
    limit, 1545 filtered out).
- **Formatting**: `rustfmt --edition 2024 --check` on all five touched review/find files passes.
  `cargo fmt --all -- --check` still reports non-owned files from parallel work; they were not
  reformatted.
- **Clippy**: `cargo clippy --workspace --all-targets -- -D warnings` reports no diagnostics in
  S-12 files. Remaining 7 errors are in non-owned/parallel files:
  `app_actor/fuse.rs:229` (`struct_excessive_bools`), `doc_actor/fuse.rs:660`
  (`fn_params_excessive_bools`), `doc_actor/translate.rs:814` (`single_match_else`),
  `doc_actor/mod.rs:479` (`struct_excessive_bools`), `runtime.rs:1260/1292/1332`
  (`items_after_statements`, `wildcard_enum_match_arm`, `collapsible_if`).
- **`xtask legacy`**: pass (no legacy API; host feature rule ok).
- **`xtask strings`**: all S-12 literals clean; remaining violation is non-owned
  `crates/gorca-core/src/browse/copy.rs:818`.
- **`xtask deps`**: dependency/environment/entry/legacy/host-feature rules pass; secret rule 14
  reports non-owned `crates/gorca-core/src/runtime.rs:1250` (`SemRole::PasswordBox`).

## Remaining / risks

- Private Firefox/Chromium document review smoke is deliberately deferred to S-17.
- Workspace gates (`fmt --all`, workspace clippy, `xtask strings`, secret rule 14) are blocked by
  unconverted work in `app_actor`, `doc_actor`, `runtime.rs` and `browse/copy.rs`; these paths
  were not edited by S-12.
- The `doc_actor::fuse` storm timing test is load-sensitive under concurrent agents (also noted by
  S-11); the failed full-suite result was kept in `/tmp/s12-test-lib-final.log`.
- Zone identification uses owner-role heuristics and local subtree offsets; object speech uses
  fused presentation wording, so zone boundaries may split a long owner paragraph at line ends
  while still anchoring to the owner node.
- No live-session behavior or real-browser parity was exercised in this slice.
