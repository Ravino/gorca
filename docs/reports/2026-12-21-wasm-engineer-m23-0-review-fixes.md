# M23-0 fact runtime — Block 8 review fixes (MF-6..MF-9, SF-1..SF-4)

Date: 2026-12-19 (report name per plan, 2026-12-21 review).
Agent: wasm-engineer. Scope: `crates/gorca-fact-api`, `crates/gorca-plugin-host`
(`fact_grant.rs`, `package.rs`), `crates/gorca-testkit` identity fixture. No commit; no live
session; all tests are in-process.

## Fixes

### MF-6 — reattach inside the Detach grace is no longer a no-op

- `crates/gorca-fact-api/src/runtime.rs:583` `attach`: an existing `(source, scope)` attachment
  now validates the grant again (tier, policy, anchors), reconfigures the port only when the
  grant changed, then drives `SourceEvent::Hello` through `apply_book_event`. From
  `Detached { purged: false }` the state machine emits `Unmask`, reopens the port and clears the
  detach timer; registers survive the grace. New error variants: `TierMismatch`,
  `GrantOutOfPolicy`.
- Regression test: `tests/runtime.rs::reattach_inside_detach_grace_resumes_and_keeps_registers`
  (state Active, port open, `Unmask` epoch, no later Purge, facts still admitted).

### MF-7 — deterministic event/notice ordering

- `crates/gorca-fact-api/src/state.rs:512` `SourceBook::apply_tracked` returns per-scope
  `{before, after, effects}`; wide-quarantine peer scopes are sorted by
  `(scope, identity name, tier)` instead of iterating the seeded `FastMap`. `apply` remains a
  compatibility wrapper over `apply_tracked` for existing callers/tests.
- `runtime.rs:1347` `apply_book_event` processes only the scopes the book changed, sorted by
  `(SourceId, Scope)`; notice dedupe therefore attributes the notice deterministically (lowest
  scope). This also fixes SF-3 (no per-event loop over every peer attachment).
- `sync_all_port_signals` sorts ports by `(source, writer)`, `sync_port_signals_for` by source,
  `maintenance` sweeps ports in sorted order, `rebuild_wheel` sorts timer entries, and
  `health()` reports `entry.identity.tier` instead of the first attachment found in a map scan.
- Regression test:
  `tests/runtime.rs::wide_quarantine_event_order_is_deterministic_across_insertion_orders`
  (4 attach insertion orders, compares full epoch/notice/admitted event key vectors; asserts
  both epoch and notice events are present).

### MF-8 — no hash-only sequence-collision decision

- `runtime.rs:249` `RegMeta` now stores the canonical fields (`value`, `basis`, `conf`,
  `ttl_ms`) and `same_fact` compares them; `Fnv`/`value_fp` are removed. A same-seq fact is a
  `Duplicate` only when all canonical fields are equal, otherwise `Collision` → `Violation`
  strike. Collisions in a hash can no longer suppress the violation.
- Regression test: `tests/runtime.rs::admission_collision_compares_canonical_fields_not_a_hash`
  (different value and different confidence at the same seq are collisions with strikes;
  identical fact is a duplicate).

### MF-9 — grant policy caps, attach validation, manifest semantics

- `crates/gorca-fact-api/src/policy.rs:38` `tier_ceilings`:
  T3 = 1024 registers, 1000/4000 tokens, 128 parked, 128 synthetic, restricted false;
  T2 = 16384 registers, 1_000_000/4_000_000 tokens, 256 parked, 1024 synthetic, restricted
  allowed; T0/T1 = 65536 registers, 100_000/400_000 tokens. `GrantPolicy::grant` clamps
  semantic/evidence masks (primary-only groups and unknown bits stripped), `min_bind` to at
  least Unique/Heuristic/Geometric, `conf_floor` to 800..=1000, rate, registers (1..=cap),
  derived port cap, parked, privacy and synthetic (Inferred only).
- `policy.rs:86` `grant_is_within_policy` validates a caller-built `SourceGrant`; `attach`
  checks `grant.tier == identity.tier`, `grant.anchors == descriptor.anchors` and
  `grant_is_within_policy`. `StableIdentity` gained the verified `tier` field (with
  `with_tier`); fixtures/testkit updated. `SourceGrant` derives `Eq/PartialEq`.
- `crates/gorca-fact-api/src/grant.rs` `class_allows` now rejects primary-only semantic groups
  for Secondary/Inferred.
- `crates/gorca-plugin-host/src/package.rs:178,1081`: optional
  `[permissions.contribute-facts] groups = [...] class = "inferred"|"secondary"` manifest table
  (closed schema; needs the `contribute-facts` grant; group names validated against
  `gorca_model::sem`; primary-only/unknown groups and bad classes rejected).
- `crates/gorca-plugin-host/src/fact_grant.rs:51` `extension_fact_grant` takes
  `Option<&ContributeFacts>`, builds the exact requested subset (default all non-primary
  semantic + all evidence), fails closed on unknown/primary-only groups or class mismatch, and
  relies on the policy clamp.
- Tests: `policy.rs` oversized T3 / primary-only / restricted / min-bind / floor / synthetic
  clamp and handwritten-grant rejection; `grant.rs` primary-only class matrix; plugin-host
  `fact_grant` subset, primary-only, class mismatch, T3 limits; plugin-host `package` manifest
  parse/refusal matrix; runtime `attach_rejects_tier_and_policy_mismatches`.

### SF-1 — expired registers no longer pin `RegisterCap`

- `RegMeta.expires_sent` makes a register a tombstone; admitted-register cap and `health`
  count only live registers (`ScopeRegs::live_len`), `has_register` only live registers.
  Tombstones retain late-seq/duplicate semantics but are bounded at `2 * max_registers` per
  scope by `ScopeRegs::trim_tombstones` (oldest expiry first, insertion-order tie-break) on
  new-register insert. Expiry itself still emits `Expired` and updates metrics.
- Test: `tests/runtime.rs::expired_registers_do_not_pin_the_register_cap` (max_registers=1,
  12 successive TTL cycles: every new subject is admitted, health live registers 0 after
  expiry, never RegisterCap, state stays Active).

### SF-2 — fair pending selection without per-batch scope scans

- `crates/gorca-fact-api/src/port.rs:193`: `FactPort` maintains a FIFO `pending_order` of
  scopes (`peek_pending_scope`, `drain_next_into`), so scope selection is O(1) amortized and a
  refilling scope cannot starve siblings on one port.
- `runtime.rs:1851` `next_pending` keeps a per-writer cursor `(SourceId, Scope)` and drains the
  next pending source/scope round-robin after it (wrap to minimum); drained extras stay FIFO in
  the writer queue.
- Tests: `shared_writer_round_robin_prevents_starvation_across_sources` and
  `same_source_scopes_share_a_port_fifo_without_starvation` (continuous refill on A, B admitted
  within bounded turns).

### SF-3 — all-peer apply overhead

Covered by `apply_tracked`: a non-wide event has one change (target scope only); a wide event
has only the affected scopes, sorted. No peer port open/close/drop/park loops on ordinary
events.

### SF-4 — unclamped slice config and unbounded `pump_round`

- `runtime.rs:864` `slice_micros_for` clamps to `min(budget, config.max(1), MAX_SLICE_MICROS=50)`;
  `pump` uses it.
- `runtime.rs:48,874`: `MAX_ROUND_MICROS = 1_000`; `pump_round` stops when the round reaches
  1 ms (or 4096 slices / interactive busy / queue empty) with `more` preserved.
- Tests: unit `runtime::tests::slice_budget_is_clamped_to_the_hard_cap`; integration
  `slice_budget_bounds_work_and_round_stops_on_interactive_lane` updated for the 50 µs clamp.

## Verification

Dedicated target `/tmp/wasm-m23-review` (`CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0`), removed afterwards. `source . ./env.sh`
from `<repo>`.

- `cargo fmt -p gorca-fact-api -p gorca-plugin-host -p gorca-model -p gorca-testkit` — clean.
- `cargo clippy -p gorca-fact-api -p gorca-plugin-host -p gorca-model -p gorca-fuse -p
  gorca-testkit --all-targets -- -D warnings` — clean.
- `cargo test -p gorca-fact-api -p gorca-fuse -p gorca-model --offline` — all pass:
  fact-api lib 51, fuse_runtime 4, runtime 24, fuse lib 68 + integration 4/10/46/2/18/5,
  model 44 + fixture 4; doc-tests pass.
- `cargo test -p gorca-plugin-host --offline` — 103 lib + integration (4, 3, 2, 1 ignored,
  12, 3, 25) pass.
- `cargo test -p gorca-testkit --offline` — 116 passed, 8 ignored.
- `cargo run -p xtask -- legacy` — clean (`legacy ok`, `host feature ok`).
- `cargo run -p xtask -- deps` / `strings` — dependency/environment/entry/legacy/hostfeature/
  secret rules pass; **strings fails only on concurrent `gorca-core` work** (rust-engineer
  M15 files): `browse/copy.rs:655,660,675,689,703` and `find/sources.rs:216` literal strings.
- `cargo clippy --workspace --all-targets -- -D warnings` — **fails only in concurrent
  `gorca-core`** (17 compile errors in `chooser/sources/elements.rs`, `find/tests.rs`,
  `review/tests.rs`, etc. mid-edit); no diagnostics in the crates touched here.
- `m23_bench` was not rerun; only its grant construction was brought within the policy
  (derived port cap, `MIN_CONF_FLOOR`, identity tier from setup; flood source uses Secondary
  T2 because the policy rejects Secondary T3). Prior M-14..M-16 numbers should be re-measured
  after M23 wiring / quiet-host run.

## Remaining / notes

- Public API additions/changes in `gorca-fact-api`: `StableIdentity.tier` (verified tier, needed
  for attach validation), `SourceGrant: Eq + PartialEq`, `RuntimeError::{TierMismatch,
  GrantOutOfPolicy}`, `MAX_ROUND_MICROS`, `MIN_CONF_FLOOR`, `grant_is_within_policy`;
  `extension_fact_grant` now takes `Option<&ContributeFacts>`. All in-repo callers updated; no
  compatibility shims.
- Tier ceilings are policy constants in `policy.rs`; concrete numeric ceilings may need owner
  tuning once add-ons and inference sidecars are measured.
- Manifest `[permissions.contribute-facts]` syntax (`groups`, `class`) is implemented by host
  parsing; ADR-0026 mentions `{ groups, layers }` in one table — ADR-0024 §2.10 and the Block 8
  review use `{ groups, class }`, which is what is implemented.
- Expired tombstones are bounded per scope at `2 * max_registers`, not time-bounded; late-seq
  detection after enough new admissions can evict an old tombstone (documented in `runtime.rs`).
- `wide_quarantine` event-order test proves insertion-order independence in one process; the
  code paths that previously depended on `FastMap` order are now explicitly sorted/min-keyed.
- No live-session or D-Bus tests were needed (transport-neutral runtime).
