# M21 S-16 — Graph seams GV-1..GV-5 and export

Date: 2026-12-21
Owner: rust-engineer
Status: implementation complete; one integration gap and one owner confirmation are open (below).

## Summary

Implemented the read-only graph seam as a pure CPU crate plus adapters, a `JumpTo` handler and the
debug export path. No Reader key path builds a snapshot; no semantic model, vector or graph actor
was added. No commit was made.

Owned changes:

- New `crates/gorca-graph/` (no tokio/transport; only `gorca-model`):
  - `src/types.rs` — `AppStableId`, `SurfaceSig`, `StableStep`, `StablePath` (12-step cap),
    `NodeFeatures` (exactly 64 bytes, asserted by test), `EdgeKind` (8 kinds), `GraphScope`,
    `GraphLimits` (default 50 000), `GraphSnapshot` (immutable CSR `Arc` slices), `GraphMeta`,
    `Privacy`, `NodeInfo` and the neutral `NodeProvider` trait.
  - `src/hash.rs` — keyed SipHash-2-4 (`hash64`/`Keyed`) with domain separation, key hex
    round-trip and reference-vector tests; `stable_tagged` for restart-stable app ids.
  - `src/keys.rs` — `GraphKeys { persistent, per_run }`; Debug hides key material; urandom key
    generation with a fallback; process-wide keys (`set_process_keys`/`process_keys`).
  - `src/stable.rs` — `StablePath::of` O(depth) ring-buffer parent walk, root surface signature,
    secret propagation and zeroed hashes below a redacted node.
  - `src/privacy.rs` — X-11 obvious-secret classifier (prompt + following lines, PEM, token
    prefixes, JWT, assignments, high-entropy runs) and node redaction (secret flag/role, X-5 app,
    terminal content with X-7 off, X-11).
  - `src/build.rs` — deterministic pre-order builder, truncation at the caller's limit, direct
    CSR edge construction (child, flow-next, relation, bounded geometry), fast keyed stable-path
    record hash, no raw text retained.
  - `src/export.rs` — streaming JSONL writer: fixed line/field order, nodes then edges, no
    timestamps and no raw text.
  - `src/tests.rs` — 20 unit tests (feature layout/flags, CSR/relations/geometry, deterministic
    truncation, 50k default bound, persistent-key restart equality vs per-run hash difference,
    12-step cap, secret subtree, canaries and JSONL determinism, X-11).
  - `benches/graph_snapshot.rs` — G1 synthetic balanced tree benchmark (10k/100k).
- `crates/gorca-mirror/src/graph.rs` + `store/mod.rs` — `MirrorRead::graph_snapshot` over the
  fused mirror (no IPC), `GraphMeta` attached per app writer/actor, redaction and `StablePath`
  helpers; 3 graph tests.
- `crates/gorca-doc/src/web/graph.rs` — `WebDoc::graph_snapshot` plus explicit
  `graph_snapshot_for`/`stable_path_with` for document id, metadata, keys and epoch; 4 tests
  including the SPA reload recall fixture (asserts ≥ 95% recall) and canary scan.
- `crates/gorca-core/src/review/graph.rs` — `Reader::graph_snapshot`/`graph_snapshot_with_keys`
  for `Surface`, `Document` and `Desktop` scopes; desktop joins surfaces and adds cross-surface
  `FlowNext`; 1 test.
- `crates/gorca-core/src/review/jump.rs`, `review/mod.rs`, `review/commands.rs`, `lib.rs` —
  `ReviewMsg::JumpTo { target, why }`, validation of surface/document/node/offset, cursor and
  browse-cursor moves, invalid-target drop; tests for valid/stale/mismatched surface, document
  offsets and desktop.
- `crates/gorca-daemon/src/graph_export.rs`, `cli.rs`, `main.rs`, `lib.rs` — `gorca debug
  graph-export` argument parsing, persistent key at `state_dir/graph-key` (created once, mode 600,
  symlink refused, never logged, read back on reuse), fixture-backed read-only JSONL export;
  daemon installs process keys at startup. 4 tests.
- `crates/gorca-model/src/redact.rs` — shared `coded_entry_is_secret(role, sem_flags)` predicate
  (satisfies the xtask secret-rule exemption instead of hand-written role comparisons).
- `xtask/src/deps.rs` — `gorca-graph` marked neutral/tokio-free with a rule that it may depend
  only on `gorca-model`; `xtask/strings.allow` — allow-list for developer-facing daemon fixture
  literals.
- `Cargo.toml` / touched crate manifests — workspace dependency wiring.

## Key choice

ADR-0035 §6 default is implemented: a persistent random resolution key in the daemon state dir
(mode 600) for `StablePath` name/step hashes so identity survives a gorca restart, and a fresh
per-run key for every `NodeFeatures`/export hash. The persistent key is not part of diagnostics
(the diagnostics bundle reads explicit files only). The owner confirmation of this split remains
open; the alternative (per-run everywhere) would drop restart-stable `StablePath` and label memory.

## CLI integration gap

The short-lived `gorca debug graph-export` process has no live graph source: there is no existing
daemon control request that returns a mirror/document/desktop snapshot, and S-16 forbids calling a
build on the Reader. The command therefore parses the ADR scope/format flags and accepts
`--fixture PATH` (a raw-tree JSON fixture for deterministic offline export and tests); without a
fixture it exits with an explanatory error. A live export needs a daemon-side snapshot request
(new control IPC or a future graph actor), which is outside the S-16 file set and the ADR's
"no graph actor" scope; that is the open integration decision.

## Verification

All builds used `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/rg_s16`, `CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_INCREMENTAL=0`, one cargo build at a time. No live session was touched.

| Check | Result |
|---|---|
| `cargo test -p gorca-graph --lib` | 20 passed |
| `cargo test -p gorca-mirror --lib` | 78 passed (3 graph tests) |
| `cargo test -p gorca-doc graph::` | 4 passed |
| `cargo test -p gorca-daemon --lib graph_export` | 4 passed (fresh run after core compiled) |
| `cargo test -p gorca-core --lib review::jump` | 3 passed (fresh run after core compiled) |
| `cargo test -p gorca-core --lib review` | 246 passed, 1 failed (`review::pointer::tests::a_terminal_point_maps_to_a_row_and_column`, concurrent S-15 pointer file), 4 ignored |
| `cargo test -p xtask` | 70 passed |
| `cargo clippy -p gorca-graph --all-targets -- -D warnings` | passed after final graph change |
| workspace clippy `--workspace --all-targets -- -D warnings` | passed before concurrent edits landed |
| `cargo run -q -p xtask -- deps` | dependency/environment/entry/strings/legacy/host-feature/secret rules passed |
| `cargo fmt --all -- --check` | our files clean; current tree fails only on concurrent edits in `crates/gorca-core/src/commands/handlers.rs` and `crates/gorca-core/src/review/commands.rs` (not S-16 changes) |

Concurrent-work caveat: the tree was being edited concurrently during verification. An in-progress
`review/commands.rs` `CopyMark { column }` edit briefly broke core compilation; it was fixed during
this run, after which `review::jump` and daemon `graph_export` passed. The full `review` filter
then failed only in the concurrent S-15 `review/pointer.rs` test (`a_terminal_point_maps_to_a_row_and_column`,
left `Some((2, 9))` vs right `Some((2, 5))`). A later attempt at `review::graph` hit a transient
type-inference error at `crates/gorca-core/src/review/commands.rs:3201` while that file was being
edited. These files are outside S-16 ownership and were not changed by this slice.

### G1 (snapshot build, background measurement)

`cargo bench -p gorca-graph --bench graph_snapshot`, synthetic balanced tree with names,
descriptions, text and geometry on the first 512 nodes; best/median/p99 over the timed runs:

- Run at load average 9.6 (available 7 GiB): 10k nodes `best=4.535ms median=4.624ms p99=5.451ms`;
  100k nodes `best=43.498ms median=44.361ms p99=48.511ms`.
- Earlier run at load average 14.5 (available 9 GiB): 10k `best=4.638ms median=4.848ms
  p99=6.047ms`; 100k `best=45.090ms median=47.401ms p99=49.227ms` (before the final scratch-buffer
  and step-count change).
- Both runs meet the 5 ms / 50 ms ceilings on best and median; the 10k p99 was 5.45–6.05 ms under
  shared host load. Results are kept here rather than overwritten.

### G2 (StablePath recall and restart equality)

- `gorca-doc` SPA reload fixture appends a fresh Region/Heading/Link section after the existing
  page; all surviving Link/Heading/Button paths are compared and the test requires ≥ 95% recall
  (the fixture retains all existing paths).
- `gorca-graph` restart test builds snapshots with the same persistent key and different per-run
  keys: `StablePath` is equal, while per-run `name_hash`/`stable_hash` differ; a different
  persistent key changes the path hashes.

### G3 (privacy, raw text, determinism, truncation)

- Canary tests plant password-field, X-11 prompt, terminal-content and X-5 app canaries and scan
  features, snapshots and JSONL for zero canary bytes (graph, mirror, doc and daemon fixture
  tests).
- JSONL tests assert byte-equal output for the same snapshot/fixed keys, zero raw text in JSONL,
  fixed node/edge line order, deterministic pre-order truncation, and the 50 000 default bound.
- Separate CLI invocations intentionally get different per-run export keys; byte equality is
  tested with fixed keys (same snapshot/keys), matching the per-run key rule.

### JumpTo

`review::jump` tests cover valid surface jump, stale/mismatched surface drop, desktop target kind
validation and document node/offset jumps including browse-cursor movement.

## Open / follow-up

1. Live `gorca debug graph-export` source (daemon control request vs fixture seam) — needs an
   architecture/orchestrator decision as described above.
2. Owner confirmation of the persistent-vs-per-run key split (ADR-0035 §6).
3. `WebDoc::graph_snapshot` uses `DocId(0)` and default metadata when called through the minimal ADR
   signature; `graph_snapshot_for` carries real document id/metadata from the core adapter.
4. Re-run workspace clippy/tests after concurrent core edits finish.
