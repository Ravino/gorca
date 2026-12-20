# M23-0 fact runtime (ADR-0024): implementation report

Date: 2026-12-21. Agent: wasm-engineer. Status: implemented in `gorca-fact-api` and the
plugin-host grant bridge; not wired into `gorca-core`/daemon (see Remaining).

## What landed

All runtime code is in `crates/gorca-fact-api/src/`:

- `port.rs` — `FactPort` per (source, writer): per-scope coalescing map keyed `(subject, group)`
  keeping the highest sequence, token bucket, port entry cap, per-scope open/close, lazy dead map
  sweeps, `OfferOutcome` (`Accepted | Coalesced | Throttled | Rejected`), redacted `PortStats`.
  `drain_into` reuses buffers and retains the map table; `offer_and_take` combines the runtime's
  lock/signal read and absorbs repeated overload while already `Throttled` (first throttle sets
  the quiet timer; flood offers do not wake the state machine per fact).
- `router.rs` — `WriterKey::{App, Doc}` and `ScopeRouter` (`DefaultRouter`), pinned scope never
  chosen by a source.
- `source.rs` — `FactSource` actor trait, `SourceCtl` (scope, cancellation, shared millisecond
  clock), `SourceExit`.
- `runtime.rs` — `SourceRuntime`: source registry with slot/generation recycling (base `0x8000`),
  attachment/state runtime, epoch join messages and `RuntimeEvent::{Epoch, Notice, Admitted,
  Expired, Released}`, admission slices with 50 µs cap and 1 µs in-flight guard, priority
  `pump_round` with interactive lane check, parked anchors (bounded 256, 5 s TTL, retry/expiry),
  TTL scheduling, maintenance draining purged register maps and closed port maps in bounded
  chunks, revoked/paused/quarantined port close, diagnostics and health. Revocation moves the
  register map to `pending_purges` (O(1) synchronous) instead of walking registers.
- `ttl.rs` — `TtlPolicy` (Inferred/Annotation default 5 min, optional Secondary, retract exempt),
  `Freshness` linear decay, 6-level × 64-slot hierarchical `TimerWheel`.
- `policy.rs` — `GrantPolicy { safe_mode }`, `GrantRequest`, tier/class rules (Secondary only
  T2FirstParty, Primary/Annotation no fused grant, port cap = registers/4, T3/T2 limits),
  `extension_tier`, first-party test grant.
- `metrics.rs` — redacted `SourceMetrics`, `SourceHealth`, `Diagnostics` (counters, source
  metadata and sizes only; no fact content or subject keys).
- `fixture.rs` — first-party descriptor/identity and `ScriptedSource` implementing `FactSource`.
- `hash.rs` — seeded non-cryptographic hasher for internal runtime tables; per-process random seed
  avoids precomputed collisions on the admission path.
- `admit.rs`/`epoch.rs`/`state.rs` extensions: `RejectReason::{PortClosed (benign), SeqCollision
  (violation)}`, `Admitted: Eq`, `truncate_page_strings`, `EpochBook::remove/forget_scope`.
- `crates/gorca-model`: `Hash` derives added to `AnchorKey`, `Subject`, `Confidence`, `Basis`,
  `PropValue`, `EvidenceValue`, `FactValue`, `Fact`, `Rect`, `Live`, `Politeness`.
- `crates/gorca-plugin-host/src/fact_grant.rs`: `fact_tier` (first-party T2, other tiers T3) and
  `extension_fact_grant` mapping package tier + effective `contribute-facts` + safe mode to a
  `gorca_fact_api::GrantPolicy` grant. Plugin-host Cargo gains `gorca-model`, `gorca-fact-api`.
- `crates/gorca-fact-api/tests/`: `support/mod.rs` test writer; `runtime.rs` 17 integration tests
  (attach/epoch, order/dedupe/collision, default TTL/expiry, quarantine/wide quarantine/reconnect,
  flood/isolation/quiet, parked retry/expiry/ParkFull, detach grace/purge, pause/resume/revoke,
  scope pinning/privacy, slice budget/interactive lane, slot generation recycle, diagnostics
  redaction, grant policy, seeded fault injection over 40 seeds); `fuse_runtime.rs` 4 tests
  against the real `gorca-fuse::SideTable`/`EpochSnapshot` (order independence, TTL expiry index
  and `Status::Expired`, revocation mask equals absent table plus release, flood isolation).
- `crates/gorca-fact-api/examples/m23_bench.rs` — M-14..M-16 benches.

Total M23-0 tests: 47 fact-api lib + 17 runtime + 4 fuse_runtime; 3 new plugin-host tests.

## Measurements (release, `/tmp/wasm-m23/target`, powersave governor)

Host conditions are printed by the bench; these were not quiet-host runs (other agents were
building/testing): loadavg 4.7–5.5 during the final runs.

- **M-14 admission** (`M23_ONLY=admit`, 20,000 facts, default 50 µs slice cap):
  per-fact offer+admit p50 0.716 µs, p95 0.883 µs, p99 0.950 µs (offer p99 0.187 µs; one-fact
  pump p99 0.753 µs); 4,096 registers at cap. Pump slices: reported p50/p99 49 µs; wall p99
  49.4 µs (max 0.54 ms under host preemption), guard keeps normal slices inside 50 µs.
  **Gates:** ≤1 µs/fact p99 — within; slices ≤50 µs — within (quiet-host confirmation still due).
- **M-15 flood** (`M23_ONLY=flood M23_FLOOD_SECS=60`, one source at 100k facts/s for 60 s):
  offered 5,999,989; accepted 128, coalesced 72, throttled 5,999,789, rejected 0; time to
  `Throttled` 2.07 ms; max registers 64 (cap 1024), max port pending 64 (cap 1024), final
  registers 64, port pending 0; other scope stayed `Active` with admitted 30,945, registers 1.
  Interleaved probe (another scope/writer, offer + one-fact pump): baseline p99 1.77 µs, during
  flood p99 10.70 µs, delta 0.009 ms. **Gates:** caps — bounded; `Throttled` ≤1 s — yes; other
  scopes unaffected — yes; K2 Δp99 ≤0.2 ms — probe proxy 0.009 ms, **not** the real core K2 loop.
- **M-16 revocation** (`M23_ONLY=revoke M23_REVOKE_TRIALS=5`, 100,000 registers per trial):
  synchronous `user_revoke` p50 14.3 µs, p99/max 16.4 µs (gate ≤0.5 ms); background purge to
  empty p50 7.09 ms, p99 7.31 ms (gate ≤1 s); epoch event with `refocus: true, purge: true` all
  5 trials; port rejected offers after revoke 5/5; final registers 0. Focus-chain/visible-window
  silence is asserted at the epoch/side-table level (`fuse_runtime.rs`), not in a live core.

## Verification

- `cargo fmt -p gorca-fact-api -p gorca-plugin-host -p gorca-model` — clean.
- `cargo clippy -p gorca-fact-api -p gorca-plugin-host -p gorca-model --all-targets -- -D
  warnings` — clean.
- `cargo test -p gorca-fact-api -p gorca-fuse -p gorca-model` — all pass (fact-api 47 lib, 17
  runtime, 4 fuse_runtime; fuse/model suites pass).
- `cargo test -p gorca-plugin-host` — all pass (101 lib + integration tests).
- `xtask legacy` — clean; `xtask build-ext` — ext-gnome-shell and ext-vte built.
- `xtask deps` / `xtask strings` — **fail only on concurrent `gorca-core/src/find/{latency,mod}.rs`
  literal strings** (rust-engineer M15 work), not on M23-0 files.
- Workspace clippy — **fails only in concurrent `gorca-core`** (`find/*`, `review/commands.rs`,
  11 errors), not in touched crates.
- `cargo test --workspace` was attempted with the dedicated `/tmp` target directory but aborted
  during compilation/linking when that 16 GB tmpfs filled (`No space left on device`); the
  target directory was removed afterwards. It did not report a test failure in M23-0 code; the
  touched-crate suites above are the authoritative runs.
- No D-Bus/AT-SPI or private session was needed: M23-0 is transport-neutral; all tests are
  in-process.

## Remaining / follow-ups

1. Wire the runtime into the core/daemon: writer pumps on the interactive lane, `RuntimeEvent`
   epoch messages feed `Epochs::join_source`/`SideTable`, `Admitted` facts become `FactIn`,
   purge/refocus triggers the re-fuse, and the settings/allow list drives `GrantPolicy`.
2. Combined M-14 (fake Secondary at 5k/s beside B-FUSE mix) and M-15 K2 Δp99 runs with the core
   loop; current numbers are isolated runtime + probe proxy. Quiet-host runs for the slice p99.
3. M16 full-equivalence at 100k through the writer's side table (only runtime purge was timed);
   M18 browser bus and M-18 binding precision remain M23.
4. Sustained flood across a full quiet window: repeated throttled offers absorb the overload
   signal after the first transition, so the quiet timer is refreshed on the next flood after
   `Quiet` returns `Active` (design choice to avoid per-offer state-machine churn).

## Risks / notes

- The fast hasher is randomized per process but not cryptographic; use only for internal tables
  (documented in `hash.rs`).
- Slice p99 on the loaded host was measured with wall-clock outliers (OS preemption); internal
  budget is enforced and the quiet-host gate rerun is still required.
- `RuntimeEvent::Admitted` boxes `Admitted`; allocation cost is included in the admission number.
