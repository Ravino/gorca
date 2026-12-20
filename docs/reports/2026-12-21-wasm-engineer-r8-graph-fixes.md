# wasm-engineer — R8 graph fixes (R8-M1, R8-S1)

Date: 2026-12-21. Base commit: `d9f348e8` (`fix: close R7 pointer and graph privacy
findings; sync M21 docs`), uncommitted working tree. No live session, no D-Bus/AT-SPI, no commit.

Scope: R8 must-fix M1 (`StablePath::of` bypassed the pre-order X-11 stream) and R8-S1
(absent-name `NodeFeatures.name_hash` regression) in `gorca-graph`, plus the document/mirror
stable-path adapters and graph-export tests.

## Changes

- `crates/gorca-graph/src/privacy.rs`
  - Split `node_explicit_redacted` (X-5 app, source `secret`, password/coded-entry role,
    terminal content with X-7 off) from `x11_stream_node` (feeds name, description, text in that
    order through one carried `SecretLines`).
  - `node_redacted_stream` keeps the X-5 short-circuit (no stream consumption) and its existing
    semantics; `node_redacted` is unchanged.
  - Added `x11_covered_ids<P: NodeProvider>`: one pre-order pass (root, depth-first in
    `children` order, visited-guarded against cycles) using the same field order as
    `build_snapshot`, returning the ids covered by the carried X-11 stream (prompt + following
    three lines, PEM blocks, tokens, assignments, high-entropy runs).
- `crates/gorca-graph/src/types.rs`
  - Added `NodeProvider::x11_covered(&self) -> Arc<HashSet<Self::Id>>` with the default
    pre-order implementation (`x11_covered_ids`). Adapters override it with a revision-keyed
    cache; the covered set depends only on tree content, not on privacy switches or graph
    metadata.
- `crates/gorca-graph/src/stable.rs`
  - `StablePath::of` consults `provider.x11_covered()` once, then combines
    `node_explicit_redacted || x11.contains(&id)` for the surface root and each ancestor step.
    Covered steps and their subtrees (ancestor propagation) now get zero `name_hash` (and a
    covered surface root gets surface `name_hash == 0`), matching the snapshot redaction.
- `crates/gorca-doc/src/web/graph.rs`
  - `SiblingCache` now stores a revision-keyed doc cache holding sibling maps and the X-11
    covered set; `DocProvider::x11_covered` uses `x11_for(revision, ...)`, computed once per
    revision outside the lock.
- `crates/gorca-mirror/src/graph.rs`, `crates/gorca-mirror/src/store/mod.rs`
  - `Shared` gained `graph_x11: Mutex<X11Cache>` keyed by `(surface, revision)` with
    `MirrorHandle::cached_x11_covered`; `MirrorProvider::x11_covered` uses it. No lock is held
    while traversing.
- `crates/gorca-graph/src/build.rs`
  - R8-S1: `NodeFeatures.name_hash` is `0` when `redacted || info.name.is_none()`. The paired
    hash is still computed for the persistent path step (which keeps hashing absent names as
    `""`), and `Some("")` still hashes the empty string.
  - Note on R8-S6 carried items: S6 X-5 meta ordering, S8 helper scale, S9 `WebJoin::key_of`,
    S10 fixture-only live export / persistent-per-run key split / `WebDoc::graph_snapshot`
    `DocId(0)` default, S11 `hit_test` partial descent are outside `gorca-graph`; no
    `gorca-graph` code was needed for them. S2/S3/S4/S5/S7 are docs/core/harness/bench scope and
    were left to their owners.

## Tests added

- `gorca-graph/src/tests.rs`
  - `x11_stream_redacts_stable_path_steps_and_subtrees`: `Password:` + `hunter2-canary`
    (+ child `descendant-canary`) + `second-line-canary` + `ordinary-after`; asserts snapshot
    records redacted with zero lengths/hashes, `StablePath::of` steps zero for prompt/value/
    descendant/second, exact persistent hash `hash64(persistent, "name", "hunter2-canary") >> 32`
    not present, ordinary step nonzero, and a covered surface root zeroes `surface.name_hash`.
  - `absent_name_has_zero_name_hash_but_path_step_still_hashes_empty`: pins `None -> 0`,
    `Some("") -> hash64(per_run, "name", b"")`, step hash of `""`, and snapshot `stable_hash`
    equal to the standalone path hash.
- `gorca-doc/src/web/graph.rs`
  - `x11_prompt_redacts_document_stable_paths_including_a_descendant`: snapshot + JSONL redaction
    and `stable_path_with` zero steps for the prompt, value, descendant and second line; exact
    persistent canary hash absent; ordinary sibling hashed.
- `gorca-mirror/src/graph.rs`
  - `x11_prompt_redacts_mirror_stable_paths_including_a_descendant`: same matrix through
    `MirrorHandle::stable_path_with` with revision-keyed caching.
- `gorca-daemon/src/graph_export.rs`
  - `x11_prompt_redacts_fixture_stable_paths_with_daemon_persistent_key`: loads the daemon
    persistent key from the state directory, builds `FixtureProvider` and checks
    `gorca_graph::StablePath::of` (default `x11_covered` path), snapshot/JSONL redaction for the
    prompt, value, descendant and second line, non-redacted ordinary sibling, and no canary text.

## Verification

All builds used `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/wasm-r8-target`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0` (target removed afterwards); `rustfmt
--edition 2024` was run on the edited files only (concurrent agents were working in other
crates, so workspace `cargo fmt` was not run).

| Check | Result |
|---|---|
| `cargo test -p gorca-graph --lib` | 24 passed, 0 failed |
| `cargo test -p gorca-doc --lib` | 39 passed, 0 failed |
| `cargo test -p gorca-mirror --lib` | 81 passed, 0 failed |
| `cargo test -p gorca-daemon --lib graph_export` | 8 passed, 0 failed |
| `cargo clippy -p gorca-graph -p gorca-doc -p gorca-mirror -p gorca-daemon --all-targets -- -D warnings` | passed, 0 warnings (34.21 s) |
| `cargo test -p gorca-daemon --lib` (`ulimit -r 0`, parallel) | 205 passed, 1 failed, 1 ignored: `plugins::tests::ten_plugins_one_slower_none_starves` (`slow plugin delivered 146 of 250`, `host load1 6.0 on 16 cores: quiet_violated=true`) |
| `cargo test -p gorca-daemon --lib plugins::tests::ten_plugins_one_slower_none_starves` | passed alone (load ~5.9 from concurrent agents); failure above is the known load-sensitive test, preserved as observed, unrelated to these changes |
| `cargo run -p xtask -- deps` | ok: 48 crates, 330 packages; env/entry/host-feature/secret rules ok |
| `cargo run -p xtask -- strings` | ok: 1214 literals, 243 allowed |
| `cargo run -p xtask -- legacy` | ok: no legacy API; host feature rule ok |

No benchmark was rerun: the snapshot hot path gained only the `info.name.is_none()` branch in
`build_node`, and the doc/mirror wide-sibling linearity tests (R7 S2) still pass under the same
timing budgets.

## Open points / risks

- Architect decisions remain for R8-S3 (record cross-node pre-order line-stream semantics in
  ADR-0002/0035 and dedupe the graph/core prompt-token tables) and R8-S2 (terminal copy
  fail-open); not changed here.
- The default `NodeProvider::x11_covered` replays a pre-order pass per call; doc and mirror
  adapters override it with a revision-keyed cache. Any future production adapter calling
  `StablePath::of` should do the same to keep per-path cost O(depth); this is documented on the
  trait method.
- `WebDoc::graph_snapshot` still defaults to `DocId(0)` (R8-S10 owner decision), unchanged.
