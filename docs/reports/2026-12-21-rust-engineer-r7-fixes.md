# R7 review fixes — rust-engineer

Date: 2026-12-21 (work performed 2026-12-20 local time).
Base inspected: `42404f17`; changes are uncommitted in the working tree.
Review: `docs/reports/2026-12-21-reviewer-r7.md` (M1–M5 and top should-fix items).

## Summary

All five must-fix findings are fixed in code and covered by regressions. The top
should-fix items S1 (key loader), S2 (`StablePath` wide siblings), S3 (G2 recall
fixture), S5 (runtime `/hit_review` tests), and S7 (`JumpTo` offsets/say-all) are
fixed or tested; S4 is documented as a residual (terminal copy without a visible
prompt) with an explicit regression test and needs owner/ADR acceptance.

## Must-fix fixes

### M1 — Screen `review_to_pointer` model selection

- `crates/gorca-core/src/review/commands.rs:5610` (`apply_pointer_hit_screen`):
  removed the app-equality fallback. Models are ranked only by identity with the
  hit: `surface == hit.surface` (0), `surface == hit.hit` (1), or
  `contains_node(hit.hit)` (2). The selected model is installed if it is not the
  current/held model; with no matching model, review starts at the hit node and
  `FlatMove::CurLine` requests a build for the hit surface.
- Regression: `crates/gorca-core/src/review/tests.rs:3296`
  `r7_m1_screen_pointer_hit_uses_the_hit_surfaces_model_never_another_windows`:
  two same-app windows with cached models; pointer over window 10 speaks
  `OtherLabel` from window 10's model, never `Ready` from window 1. With window
  10 uncached, the only build requested is for window 10 and cursor nav is node 11.

### M2 — Failed build / interrupting `JumpTo` stale mode-switch state

- `crates/gorca-core/src/review/commands.rs:427-444`: added
  `review_cancel_pending`, `clear_pending_switch`, and `abandon_pending` (idle op
  plus `switch_target`/`pending_kind`/`pending_phrase` cleared). Used in
  `on_built` failure and superseded paths (`:2246`), pointer hit application,
  focus/app/text exits, and `abandon_pending` sites.
- `crates/gorca-core/src/review/jump.rs:49`: a valid `JumpTo` cancels both
  say-all states, advances the epoch when one was active, and calls
  `abandon_pending` before placing the cursor.
- Regressions: `review/tests.rs:3377`
  `r7_m2_failed_build_clears_mode_switch_state_for_queued_and_next_keys` (queued
  `ModeNext` after a failed Screen build announces/runs Object and requests no
  rebuild; a later `ModeNext` cycles from Screen to Object) and `:3454`
  `r7_m2_jump_to_interrupt_clears_mode_switch_and_late_build_is_silent` (fields
  cleared, late build silent, no stale `screen review` announcement).
- The successful R6 M4 resume path (queued mode switch across a successful
  build) is unchanged and still passes `r6_m4_mode_switch_resume_keeps_its_kind_with_a_queued_key`.

### M3 — X-11 prompt state carried across nodes

- `crates/gorca-graph/src/privacy.rs:204`: `SecretLines::field_is_secret`
  feeds multi-line fields through the streaming classifier; `:330`
  `node_redacted_stream` feeds name, description and text in order and preserves
  state even when a node is explicitly secret. A byte-class fast reject table
  keeps the common non-secret path allocation-free.
- `crates/gorca-graph/src/build.rs:129`: traversal pops pending nodes in true
  pre-order and runs one `SecretLines` stream across siblings and subtrees
  (`:152`), including the surface signature (`:327`). Redacted records carry zero
  name/desc/text hashes and lengths and keep role/structure. The existing graph
  expectation that a node after `Password:` is covered was updated.
- Regressions:
  - builder: `crates/gorca-graph/src/tests.rs:722`
    `x11_prompt_state_carries_across_sibling_nodes_and_redacts_continuations`
    (prompt + 3 following sibling lines redacted with zero lengths/hashes, role
    preserved; ordinary nodes after the window not redacted; JSONL has no canary);
  - mirror adapter: `crates/gorca-mirror/src/graph.rs:576`
    `x11_prompt_state_carries_across_mirror_siblings_into_jsonl`;
  - doc adapter: `crates/gorca-doc/src/web/graph.rs:635`
    `x11_prompt_state_carries_across_document_siblings_into_jsonl`;
  - daemon fixture/JSONL: `crates/gorca-daemon/src/graph_export.rs:899`
    `x11_prompt_state_carries_across_fixture_nodes_in_jsonl` (exactly 4 redacted
    node lines, all zero-valued features, no raw canary).
- Semantics note: a prompt line is one line of the stream; the next three
  non-empty name/description/text fields (in pre-order, across nodes) are
  covered. A node with prompt + text consumes two lines itself.

### M4 — Inverse window matching WM-3 and no fallthrough

- `crates/gorca-core/src/review/pointer.rs:449-495`: added `InverseMatch` and
  `select_inverse`: exact-title pool when any candidate matches the title; a
  single candidate is selected; ties require `window.focused` and exactly one
  active hint; anything else returns `None` (ambiguous refusal).
- `crates/gorca-core/src/runtime.rs:2237` (`hit_review`): collects candidates
  with title/active inputs, selects exactly one via `select_inverse`, performs
  exactly one hit test within the remaining 500 ms total budget (150 ms pointer
  window, 250 ms hit test), and never falls through on a miss. The
  `pointer_window` call is wrapped in its own deadline (`:2247`).
- Pure regression: `review/pointer.rs`
  `wm3_inverse_prefers_title_then_focus_and_refuses_ambiguity`.
- Runtime regressions in `crates/gorca-core/src/runtime.rs`:
  `:3825` focused two-same-title candidates select one active candidate and
  hit-test only it (plus sub-deadline assertions; unfocused tie refused);
  `:3881` two active same-title origins refused with zero hit tests; exact-title
  miss is final (one hit test, no fallthrough); `:3930` Shell `window == 0`
  stage path; `:3961` hidden window `NotVisible` with no requests; `:3978`
  500 ms total budget cuts a hung hit test after slow locate/pointer work.

### M5 — G1 10k p99 ≤ 5 ms

Changes:
- `crates/gorca-graph/src/hash.rs:122`: `hash64_pair` computes the two SipHash-2-4
  values (persistent step and per-run name) in one pass with interleaved states.
  Its test `paired_hash_equals_two_single_hashes` checks exact equality against
  two independent `hash64` calls across lengths/domains; reference SipHash vectors
  still pass.
- `crates/gorca-graph/src/build.rs:366`: builder computes the pair once per
  non-redacted node (none for redacted), `char_count` (`:498`) fast-paths ASCII,
  and geometry uses a compact `GeomNode` struct (`:535`) with the same
  nearest-below/right/tie-break ordering.
- `privacy.rs` fast reject avoids allocation/scanning on ordinary names.

Benchmark: `cargo bench -p gorca-graph --bench graph_snapshot` (optimized bench
binary, `. ./env.sh`, nice 10, host shared with the live desktop; synthetic
balanced tree; 30 iterations minus 2 warmup, so p99 is the second-worst sample).
Old runs are preserved; baseline was measured in this fix session before the
optimizations, reviewer/author runs are from `/tmp/gorca-r7-logs/`.

| Run | Conditions | 10k best / median / p99 | 100k best / median / p99 | Log |
|---|---|---|---|---|
| S-16 report (load 9.6) | shared host, powersave | 4.535 / 4.624 / **5.451 ms** | 43.498 / 44.361 / 48.511 ms | review report |
| S-16 report (load 14.5) | shared host, powersave | 4.638 / 4.848 / **6.047 ms** | 45.090 / 47.401 / 49.227 ms | review report |
| Reviewer run 1 | shared host, powersave | 4.564 / 4.635 / **5.392 ms** | 43.110 / 43.986 / 44.972 ms | `/tmp/gorca-r7-logs/bench-graph.log` |
| Reviewer run 2 | load 2.82, 11.1 GB avail, powersave | 4.357 / 4.456 / **5.572 ms** | 41.200 / 42.175 / 43.876 ms | `/tmp/gorca-r7-logs/bench-graph-run2.log` |
| Fix baseline (02:14) | load ~3.8, ~14 GB avail, powersave | 4.228 / 4.293 / **5.400 ms** | 39.812 / 40.352 / 41.785 ms | `/tmp/gorca-r7fix-bench-baseline.log` |
| Fix run 1 (02:34) | load 4.39, 11.0 GB avail, powersave | 2.268 / 2.362 / **3.502 ms** | 21.721 / 21.966 / 23.983 ms | `/tmp/gorca-r7fix-bench-final-1.log` |
| Fix run 2 (02:34) | load 4.43, 11.1 GB avail, powersave | 2.265 / 2.327 / **2.797 ms** | 21.717 / 22.129 / 22.804 ms | `/tmp/gorca-r7fix-bench-final-2.log` |
| Fix run 3 (02:34) | load 4.43, 11.0 GB avail, powersave | 2.241 / 2.382 / **3.362 ms** | 21.631 / 22.151 / 22.841 ms | `/tmp/gorca-r7fix-bench-final-3.log` |

All three final runs meet both G1 ceilings on p99: 10k p99 2.797–3.502 ms
(ceiling 5 ms), 100k p99 22.804–23.983 ms (ceiling 50 ms); medians roughly halve
from the baseline. `#[inline(always)]` was replaced with `#[inline]` to satisfy
clippy's `inline_always` deny; the final runs above include that change. Earlier
post-optimization runs are preserved as `/tmp/gorca-r7fix-bench-{2..8}.log`.

## Should-fix fixes

### S1 — Key loader FIFO/non-regular/bounded/TOCTOU

- `crates/gorca-daemon/src/graph_export.rs:164` `read_key_file`: opens with
  `O_NOFOLLOW | O_NONBLOCK`, checks `fstat` regular file on the descriptor,
  tightens loose modes with `fchmod` on that same descriptor, reads at most 65
  bytes, requires exactly 32 hex digits plus optional `\n`, and maps all failures
  to fixed messages that never echo key bytes.
- `:216`/`:257`/`:270` creation writes a complete mode-600 temp file (`create_new`,
  `O_NOFOLLOW`, `fsync`), publishes by `hard_link` (no replace; loser reads the
  winner's complete file), and cleans temp files on every path. Startup remains
  synchronous but bounded/non-blocking: a FIFO is refused immediately.
- Tests: `graph_export.rs:724`
  `key_loader_refuses_fifo_symlink_directory_oversized_and_tightens_mode` (FIFO
  returns `<400 ms`, directory/symlink refused with target mode untouched,
  malformed/oversized refused without leaking content, loose valid key tightened
  to 0600, no-trailing-newline key accepted) and `:802`
  `concurrent_key_creation_publishes_one_complete_key` (two threads agree on one
  key and leave only `graph-key` in the directory).

### S2 — `StablePath` O(depth) on real adapters

- Doc: `crates/gorca-doc/src/web/graph.rs:25` adds a revision-keyed lazy
  per-parent sibling map (`SiblingCache`), stored on `WebDoc` (`doc.rs:158`;
  clones start empty). `sibling_index` (`:157`) reads the cached map in O(1) after
  the parent's children are indexed once; revision changes rebuild lazily.
- Mirror: `crates/gorca-mirror/src/store/mod.rs:429`/`:539` adds a
  `(surface, revision)`-keyed per-parent sibling map; `graph.rs:133` uses it.
  Updates bump revision and invalidate lazily.
- Tests: `crates/gorca-doc/src/web/graph.rs:514`
  `stable_path_wide_siblings_cost_is_linear_not_quadratic` (1000 vs 4000 links:
  time ratio bounded, 4000 paths <500 ms, and insertion of a new first sibling
  after caching shifts index 0→1); `crates/gorca-mirror/src/graph.rs:725`
  `mirror_stable_path_wide_siblings_is_linear_and_revalidates_on_change` (same
  ratio/absolute bound plus mirror revision invalidation). The doc graph suite
  (including 5k wide paths) finishes in 0.02 s; mirror graph suite in 0.06 s.

### S3 — G2 recall fixture strengthened

- `crates/gorca-doc/src/web/graph.rs:411`
  `stable_path_recall_on_mutating_spa_reload_fixture_at_least_95_percent`:
  40 repeated sections × (heading + 8 links + button) = 400 target nodes. The
  reload mutates the existing document in place: insert a Link before section 0's
  links, reorder two siblings in section 1, remove a middle link in section 2,
  rename a sibling in section 3, and append a fresh section. It matches logical
  `(role, name)` survivors, asserts changes really occurred, removed/renamed
  nodes are gone/new nodes present, and survivor recall is ≥95% (exact pinned
  counts: 385/398 unchanged = 96.7%, 13 paths changed by the mutations).

### S4 — Terminal copy fail-open residual (documented, not changed)

- `crates/gorca-core/src/review/tests.rs:3596`
  `r7_s4_terminal_screen_copy_is_fail_open_when_the_prompt_scrolled_off`:
  with `Password:` + following lines visible, projection drops the prompt and the
  next three lines and returns `fifth line`; with only the visible continuation
  rows (prompt scrolled off), projection returns them verbatim. This records the
  current fail-open behavior explicitly; a terminal `LineModel` contains only
  visible rows, so a real fix needs terminal-snapshot lookback state or an
  owner/ADR decision to fail closed for all terminal copy. Recommendation: record
  the accepted limitation in ADR-0035 (or provide lookback in `TermSnapshot`)
  before changing copy behavior.

### S5 — Runtime hit-review tests

- Covered by the five `runtime::tests::hit_review_tests` listed under M4,
  including tightened 150 ms pointer-window and 250 ms hit-test sub-deadline
  assertions and the 500 ms total-budget assertion. Existing
  `cargo test -p gorca-core --test pointer` still passes 9/9.

### S7 — `JumpTo` offset validation and say-all cancellation

- `crates/gorca-core/src/review/jump.rs:106`: Surface offsets are validated
  against `zone::flat_text` scalar length (`off >= len` rejected); Desktop
  offsets are ignored (position offset 0). `review_jump_to` cancels running text
  and line say-all and advances the epoch.
- Regression: `review/tests.rs:3501`
  `r7_s7_jump_to_validates_surface_offsets_ignores_desktop_offsets_and_stops_say_all`.

## Verification

All commands sourced `. ./env.sh` and used
`CARGO_TARGET_DIR=/tmp/gorca-r7fix-target CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=8`.
Logs are under `/tmp/gorca-r7fix-logs/` unless noted.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | passed after fixing `inline_always`, type complexity aliases and test lints |
| `cargo test -p gorca-core --lib` | 1629 passed, 0 failed, 10 ignored, 68.29 s (`core-lib.log`) |
| `cargo test -p gorca-core --lib review::` (post-clippy) | 218 passed, 0 failed, 3 ignored (`core-review-postclippy.log`) |
| `cargo test -p gorca-core --lib hit_review_tests` | 5 passed (`core-hit-postclippy.log`) |
| `cargo test -p gorca-core --lib r7_` | 5 passed (`core-r7-postclippy.log`) |
| `cargo test -p gorca-core --test pointer` | 9 passed (`core-pointer.log`) |
| `cargo test -p gorca-graph --lib` | 22 passed, 0.37 s (`gorca-graph-lib-postclippy.log`) |
| `cargo test -p gorca-doc --lib` | 38 passed, 0.02 s (`gorca-doc-lib-postclippy.log`) |
| `cargo test -p gorca-mirror --lib` | 80 passed, 1.01 s (`gorca-mirror-lib-postclippy.log`) |
| `cargo test -p gorca-daemon --lib` (first run) | 204 passed, **1 failed**: unrelated `topology::tests::a_missing_rtkit_does_not_stop_the_arm` got `fifo:15` instead of `none` because the shell has `ulimit -r 95` (preserved `gorca-daemon-lib.log`) |
| `(ulimit -r 0; cargo test -p gorca-daemon --lib)` | 205 passed, 0 failed, 1 ignored (`gorca-daemon-lib-ulimit0.log`) |
| `cargo run -q -p xtask -- deps` | dependency/environment/entry/strings/legacy/host-feature/secret rules ok (48 crates, 330 packages; 1205 literals, 243 allowed) |
| `cargo run -q -p xtask -- strings` / `legacy` | ok |
| `cargo bench -p gorca-graph --bench graph_snapshot` | three final labeled runs: 10k p99 3.502 / 2.797 / 3.362 ms; 100k p99 23.983 / 22.804 / 22.841 ms (logs above) |

## Remaining / open

- **S4 terminal copy:** residual fail-open for scrolled-off prompts remains;
  documenting test added, but owner/ADR acceptance (or terminal lookback state)
  is still needed.
- **M5 measurement scope:** G1 bench is still the synthetic balanced-tree provider;
  it does not exercise real mirror/doc `ArcSwap` adapters on the cpu pool. The
  ceilings are met on the required host bench with preserved runs, but a real
  adapter/pool benchmark was not added.
- **Daemon test environment:** `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
  needs `ulimit -r 0` on this host; first-run failure is preserved and unrelated
  to these changes.
- **Other reviewer should-fix items not in the assigned top list** (S6 X-5 meta
  ordering, S8 DevicePixels missing-monitor inverse, S9 `WebJoin::key_of` scan,
  S10 carried items, S11 probe notes) were left unchanged.
- **M3 follow-up:** reviewer asked the architect to confirm cross-node X-11
  interpretation; implementation follows ADR-0002 X-11(a) line stream semantics
  (prompt + next 3 fields across siblings/subtrees), with the exact sibling
  canary tests above.
