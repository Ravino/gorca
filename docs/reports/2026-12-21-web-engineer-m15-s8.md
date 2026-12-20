# M15 S-8 — Elements list source and browse actions

Run date: 2026-12-19 (report path per plan: 2026-12-21). No commits made; no live
session touched; builds used a dedicated target outside the repo.
Agent: web-a11y-engineer
Plan: `docs/reports/2026-12-20-architect-m15-m21-plan.md` §S-8; `docs/adr/0034-chooser-prompt-modes-lists-find-copy.md` §2.4, §2.7, §2.8, W4.

## What landed

- `crates/gorca-core/src/chooser/sources/elements.rs` (new): `ElementsSource` over `DocRead`.
  - Categories in display order: headings, links, landmarks, form fields, buttons, tables; empty
    categories are dropped at open; `is_empty()` lets the command speak "no elements" without a mode.
  - Counts are treap `Cat::*` ranked counters: `HEADING`, `LINK`, `LANDMARK + REGION`,
    `FORM_FIELD - BUTTON` (buttons have their own category), `BUTTON`, `TABLE`.
  - Selection is O(log n + page): one ranked `kth` seek, then `next` walking for single-bit
    categories; a binary-search merge over the two ranked landmark bits; a binary-search
    k-of-`FORM_FIELD` over the `BUTTON` rank for form fields, then `next` walking. Labels/details
    come from the fused entry through
    `browse::present::{element_label, element_detail}`; a value and the text/detail of a secret
    node never enter an item.
  - `ItemState` maps visited/checked/expanded/selected/current and `secret_stripped` (existing
    `STATE`/`IR SECRET` paths); heading level uses `ChooserItem.level` (`LEVEL`); table size,
    landmark kind and role words use `DESCRIPTION`.
  - Filtering folds through `chooser::filter_fold`; a category above `COLD_FILTER_ITEMS` builds
    its key list on a background worker (tokio `spawn_blocking` or a named thread), checks a
    generation counter every `FILTER_CHECK_EVERY`, pins the UI language with `i18n::scoped`, and
    drops its snapshot before replying. Key lists are cached per document revision.
  - Actions: `Move` always for an attached doc node; `Activate` second for attached links, form
    fields and buttons. `validate` checks the doc id and `is_attached` in the current snapshot.
- `crates/gorca-core/src/browse/present.rs`: `element_label`, `element_detail`, `clean_element_label`,
  landmark phrases and role words (`password field` for secret fields; table dimensions via the
  existing `WebTableWith` message and report descriptions).
- `crates/gorca-core/src/browse/elements.rs` (new): `browse.elements_list` (requires an active
  browse document; loading says `web.loading`, focus/inactive says `web.not_in_page`; empty page
  says "no elements" with no mode); `elements_move` (content start -> cursor -> `line_items` ->
  speech, pass grabs, cursor signature, scroll timer; same shape as find jump); `elements_activate`
  (browse Enter parity: pass-through fields use `WebEv::Activate` -> `Focus` cause Auto and
  `DocAction::Focus`; links/buttons/toggles emit `DocAction::Click` with the activated/click target
  state).
- `crates/gorca-core/src/chooser/reader.rs`: `ItemKey::Doc` dispatch for `Move` and `Activate`;
  first utterance leads with the source title when the category status is shown (`elements list ...
  headings, N items`) and with the category title otherwise.
- Wiring: `browse/mod.rs` and `chooser/sources/mod.rs` modules; `commands/table.rs`
  (`browse.elements_list` now `Implemented`, contexts left `ANY` because the presets bind it
  globally); `commands/handlers.rs` dispatch; `browse/commands.rs` `browse_command_inner`.
- i18n: en/ru `system.msg` entries (`chooser-title-elements`, six category titles,
  `chooser-no-elements`, `chooser-role-password-field`).

## Tests

- `chooser::sources::elements::tests` (9 tests): categories, counts, labels, details, actions,
  composite index order, secret label/detail/value exclusion (`hunter2` never appears), filter
  folding (`ё`/`е`, case, label+detail search), empty document, invalid item stays open, 10k-node
  synthetic `WebDoc` (`synth::page(10_000, 5)` + `fuse_spec`) counts/pages/labels/filter, a
  secret password field added to the 10k page and an invalid item on it, cold filter over 2,100
  links with a listener (Pending -> worker reply -> cached), revision change refreshing counts
  and cached keys, PresIr field-kind audit, report-flag gating and first-utterance words.
- `browse::tests` (4 tests): open on the small rig page (title + first item + status), Move by
  Accept, link Activate Secondary -> `DocAction::Click`, field Activate Secondary ->
  `Mode::Focus`/`WebMode::Focus{Auto}` + `DocAction::Focus`, empty page -> "no elements" without
  opening.
- `chooser::sources::elements::w4_latency` (`#[ignore]`, release): 10k-node synthetic doc, opens
  the list 400 times from browse mode and measures command -> first speech.

## Verification

All commands ran from `<repo>` after `. ./env.sh` with
`CARGO_TARGET_DIR=/tmp/gorca-s8-target` (removed afterwards).

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` | pass (final incremental 7.9 s; full run 45.9 s) |
| `cargo clippy -p gorca-core --all-targets --offline -- -D warnings` | pass (15.7 s) |
| `cargo test -p gorca-core --lib --offline elements` | 13 passed, 1 ignored (W4) |
| `cargo test -p gorca-core --lib --offline -- --test-threads=1` | 1486 passed, 0 failed, 8 ignored (189.8 s) |
| `cargo test -p gorca-i18n --offline` | 28 passed |
| `cargo run -p xtask --offline -- deps` | all rules ok (47 crates, 329 packages) |
| `cargo run -p xtask --offline -- legacy` | legacy/host-feature ok |
| `cargo run -p xtask --offline -- strings` | ok (1109 literals, 225 allowed) |
| `cargo test --release -p gorca-core --lib chooser::sources::elements::w4_latency -- --ignored --nocapture` | pass (see W4 below) |

### W4 (10k nodes, open -> first item)

Command:
`cargo test --release -p gorca-core --lib --offline chooser::sources::elements::w4_latency -- --ignored --nocapture`

Output (final build; a first build measured p50 41.4 µs, p99 47.7 µs):
```
W4 10k nodes elements open -> first item: p50 50.014µs p99 83.678µs (ceiling 50 ms, target 15 ms)
```

- `p99` is 84 µs against the 15 ms target and 50 ms ceiling. The test is `#[ignore]`; rerun with
  the command above on a quiet host. The result is from the final working tree.

## Risks / open questions

- Browser private-session checklist (Firefox/Chromium gorca+F7) belongs to S-10 with test-engineer.
  Their S-10 snapshot predates S-8; `crates/gorca-bench/src/e2e/m8_steps.rs:604` still marks
  `EL.open` XFAIL with the old "Planned(M7)" reason. After merge it should be un-xfailed and the
  elements checklist rerun; the title is "elements list" (ru "список элементов"), matching the
  step's expected phrase, so the xfail reason is the only change needed there before the rerun.
- The full `cargo test -p gorca-core --lib` run passed serially (1486/0/8 ignored). Default
  parallel runs on the shared host hit pre-existing load-sensitive timing gates
  (`doc_actor::fuse`, CH1) while other agents built; each passed isolated and in the serial run.
  S-8 tests never fail.
- S-9a runs concurrently in shared `browse/mod.rs`, `browse/commands.rs`, `commands/table.rs` and
  workspace catalogs; merge order is S-7 -> S-8 -> S-9a.
