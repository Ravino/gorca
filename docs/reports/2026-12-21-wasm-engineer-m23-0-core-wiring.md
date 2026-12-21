# M23-0 core/daemon wiring: implementation and measurements

Date: 2026-12-21. Agent: wasm-engineer. Status: wired and tested; no commits. Host not quiet
(other agents active throughout: loadavg 2.6-6.4 on the K2 runs, 4.6-6.4 at the B-FUSE bench
starts, governor `powersave` on 16 CPUs). Release builds used
`CARGO_TARGET_DIR=/tmp/gorca-wasm-bench`, `CARGO_PROFILE_RELEASE_DEBUG=0`,
`CARGO_BUILD_JOBS=6`, sourced from `. ./env.sh`.

## What was wired

- `crates/gorca-core/src/fact_runtime.rs` (new): process-wide `FactEngine` sharing one
  `SourceDirectory`, with per-writer `FactRuntime { engine, scope }`, `FactNodeIndex` and
  `WriterLookup` (`ScopeLookup` over the real `Ivm`). It owns source registration/attachment
  (`SourceRuntime`, `FactSourceSpec`, `SourceGrant`), bounded `FactPort::pump` slices, event
  routing back to writers, and shutdown/directory cleanup. `FactEngine` exposes `tick()`,
  `wake_pending()`, `register_wake()`/`WakeGuard`, `close_scope()`, `forget_scope()` and
  `counters_extra()`; `FactRuntime` stages events, maps `RuntimeEvent::{Admitted, Epoch, Expired,
  Released, Notice}` onto `gorca-fuse` inputs (`Input::Fact`, epochs, source state, release and
  TTL expiry), and restores/replays state after an engine rebuild (`restore_writer`).
- App and document writers (`crates/gorca-core/src/app_actor`, `crates/gorca-core/src/doc_actor/fuse.rs`)
  create a writer scope (`app_scope` / `doc_scope`), register a `Notify` wake callback, pump bounded
  slices on their turn and emit `Input::Tick` from `engine.now_ms()` so admission timestamps and
  the runtime TTL wheel share one clock. Document node keys encode the document index
  (`doc_node_key`/`doc_idx_of`). Core wires a `fact-runtime` task with a 1 ms skipped-missed-tick
  interval calling `wake_pending()`, and `engine.tick()` every 50 ticks. Reset releases plugin
  sources, discards stale mailbox events and restores attached sources; document reset/retire
  closes its scope (`FuseStage::close`); app exit closes its scope; Core shutdown calls
  `engine.shutdown()` and cleans up the directory.
- Plugin fact sources: `ScopeRunner::fact_sources(GrantPolicy)` (default maps tiers/classes and
  refuses everything in safe mode); scoped descriptor names `"{id}#c{connector}:{serial}[:d{doc}]"`
  keep ordering and per-writer uniqueness while stable identity stays the plain plugin id for
  shared peer quarantine/revocation memory. Plugin S4 inferred facts are admitted through the
  runtime `FactPort` (`Subject::Node`, confidence 850 milli, 600 s TTL); S1 computed patches stay
  direct `Ivm::set_computed`/`retract_computed` as before.
- Daemon (`crates/gorca-daemon/src/plugins.rs`, `lib.rs`, `wire_sources.rs`): optional plugin fact
  grant comes from package tier, manifest `[permissions.contribute-facts]` class and effective
  grants (`Perms::CONTRIBUTE_FACTS`) via `gorca-plugin-host`'s `fact_grant` bridge; safe mode
  yields no grant/source. `Core::with_fact_safe_mode(safe_mode)` installs the engine; liveness stats
  include `facts=...` and the counters/diagnostics extra block includes `facts.counters_extra()`
  (redacted counters only, no fact content). `wire_sources.rs` documents that non-primary
  sources (plugins now; browser bus/Newton later) register through the shared directory and the
  core never imports connector types.
- `gorca-fact-api` stays pure (no core/connector imports). No compatibility shims.

## Contracts and security preserved

- FUSE order independence: document test `runtime_source_facts_are_order_independent_across_two_sources`
  feeds two sources in both offer orders and compares the fused description (equal, order-free).
- Epochs/cancellation, TTL expiry, revocation, quarantine, throttling, detach and release are
  applied from runtime events to the writer's `Ivm`/state; tests cover TTL admit+expire, scope
  close/reset, quarantine/throttle, revoked/hung sources and clean/faulted source actors.
- Dead/hung/faulted sources are actor-isolated (`tokio` tests with `ExitSource` and a pending
  `HungSource`); revoking/closing a hung scope returns immediately.
- Safe mode: `FactEngine::new(safe_mode)`/GrantPolicy refuses all sources and grants; plugin
  defaults and daemon `plugin_fact_spec` return `None` in safe mode.
- Plugin `fact_grant` bridge test checks the manifest-declared contribution form against the
  effective grant form (first-party T2, third-party/T3, secondary, bad class, missing
  permission, safe mode).
- Existing X-5/X-6 secret behaviour and TTL/quarantine/revocation runtime tests remain green;
  facts entering the model carry no raw text from runtime diagnostics.

## Tests and gates

- `cargo fmt --all` and `cargo fmt --all --check` — clean.
- Workspace `cargo clippy --workspace --all-targets -- -D warnings` — clean (after fixes in
  `gorca-core`, `gorca-fuse/src/ivm.rs`, `gorca-bench`).
- `cargo test -p gorca-fact-api` — 54 lib, 4 `fuse_runtime`, 26 `runtime` tests pass (a loaded
  first run failed the existing `slice_budget_bounds_work_and_round_stops_on_interactive_lane`
  with processed 2 vs 3; isolated rerun and full rerun passed).
- `cargo test -p gorca-core` — 1662 lib passed (10 ignored), integration suites 7 pipeline,
  9 pointer, 10 secret_x5_x6 passed; new tests in `fact_runtime.rs` (6), `doc_actor/fuse.rs` (3)
  and `plugin_port/tests.rs` (2) all pass.
- `cargo test -p gorca-plugin-host --lib fact_grant` — 5 pass (new
  `effective_form_matches_declared_and_consent_form`). Full `gorca-plugin-host` suite: 103 passed,
  1 unrelated pre-existing failure `watch::tests::it_reports_trust_changes_package_edits_and_new_packages`
  (`timed out waiting for trust settle`; reproduces isolated, file untouched).
- `cargo test -p gorca-daemon --lib` — 207 passed, 1 ignored, 1 host-environment failure
  `topology::tests::a_missing_rtkit_does_not_stop_the_arm` (`left fifo:15 right none`) because
  this shell inherits `ulimit -r 95`; rerun with `ulimit -r 0` passes. New daemon test
  `plugin_fact_spec_reduces_manifest_and_effective_grants` passes.
- `cargo run -p xtask -- deps` / `strings` / `legacy` — all pass (`xtask/strings.allow` updated
  for the new redacted counters/stats literals; `legacy-role-type` exempts model `PropValue::`
  variants in `fact_runtime.rs`, `PropValue::Role` is a fact variant, not the legacy role API).
- `/gate` was run for the touched crates (workspace clippy/tests above; full workspace test not
  rerun because of the disk/time budget and known unrelated failures above).

## Benchmarks

### Combined B-FUSE + runtime lane (release bench, `gorca-bench/benches/fuse.rs`)

New `RuntimeLane` drives a fake Secondary T2 `SourceRuntime`/`FactPort` source (real
`gorca-fact-api` admission) at 5,000 facts/s beside the existing B-FUSE mix (100k nodes, 100
patches, primary mixed events at 10k/25k/50k ev/s, per-event and batched 1 ms). `RtLookup`
resolves node anchors against the real `Ivm`; pump slices are timed separately and admitted
events become `Input::Fact` inside the writer turn. Result JSON:
`bench/m22a/results/2026-12-21-wasm-core-wiring-runtime-fuse.json`; baseline B-FUSE storm (same
release bench binary, `M22A_ONLY=storm`, no runtime lane):
`bench/m22a/results/2026-12-21-wasm-core-wiring-baseline-fuse.json`.

Host states: runtime `load=6.42 17.66 21.53` at start / `5.20 15.96 20.79` at end, governor
powersave, 16 CPUs, no pinning, memory pressure some (avg60 0.37 -> 0.19); baseline
`load=4.64 15.48 20.59` start / `3.68 14.04 19.91` end, governor powersave, 16 CPUs, pressure
some (avg60 0.16 -> 0.08). Host was not quiet.

Runtime lane per run (10k/25k/50k ev/s, per-event / batched): offers 30,000 each, admitted
29,987-30,000 (4-13 coalesced, 0 throttled, 0 rejected); offer p99 0.327-0.423 us. Slice
wall p99 per-event 1.518-2.801 us, batched 5.378-6.095 us; slice/admitted fact p99 per-event
1.518-2.801 us, batched 1.064-1.199 us. Worst slice max 1.33 ms (host preemption outlier).

| gate | measured | result |
|---|---|---|
| M-11a with runtime lane, per-event p50 <=3 us, p99 <=10 us | p50 4.01 us, p99 16.43 us, p99.9 40.8 us | **FAIL** |
| M-14 combined admission: offer p99 + slice/admitted p99 <=1 us | 0.423 + 2.801 = 3.224 us (worst components from separate rates/modes; 10k/s per-event detail offer 0.372, slice 2.801) | **FAIL** |
| M-14 slice wall p99 <=50 us | 6.09 us | PASS |
| M-11c priority event -> sink p99 <=100 us | 6.6 us | PASS |
| M-11b capacity: writer busy <=25 % at 50k ev/s + 5k facts/s | 21.3 % | PASS |
| baseline M-11a (no runtime lane) p50 <=3 us, p99 <=10 us | p50 3.94 us, p99 16.76 us, p99.9 30.8 us | **FAIL** (pre-existing under host load) |
| baseline M-11b / M-11c | 20.4 % / 7.3 us | PASS / PASS |

The runtime lane adds roughly 0.07 us at p50 and does not worsen loaded p99 vs baseline (noise),
so loaded M-11a is a pre-existing host-load result, not a regression. The combined M-14
per-fact p99 is not within the 1 us budget on this loaded host; the earlier isolated `m23_bench`
measured 0.950 us offer+admit p99 without the real `Ivm` anchor lookup. Quiet-host confirmation of
both B-FUSE and M-14 remains open.

### Real K2 A/B (release, private isolated session)

Command per run: `tests/harness/run-isolated.sh <repo>/target/release/e2e run --label <label>
--repeats 1 --only K2 --allow-stale-reader --reader daemon:<binary>,--impersonate-orca
--reader-env GORCA_M1=1 --reader-env GORCA_M1_STRICT=1 --out <dir>`, alternating base/new 3 times,
1200 chords per run, voicego mock backend, topology arm `lanes-rtx1`. Baseline binary built from
`git archive HEAD` (`/tmp/gorca-base`, same release flags/commit `be61c592`), new binary built
from the working tree. Results preserved in
`docs/reports/2026-12-21-wasm-engineer-m23-0-core-wiring-k2/` (`m23-k2-{base,new}-{1,2,3}/`).

| run | start load | p50 ms | p99 ms | p99.9 ms | lost | not_consumed | superseded |
|---|---|---|---|---|---|---|---|
| base-1 | 4.31 | 0.412 | 0.802 | 1.096 | 0 | 0 | 0 |
| base-2 | 3.44 | 0.449 | 0.905 | 1.040 | 0 | 0 | 0 |
| base-3 | 2.61 | 0.471 | 0.890 | 0.940 | 0 | 0 | 0 |
| new-1 | 3.60 | 0.433 | 0.883 | 1.259 | 0 | 0 | 0 |
| new-2 | 2.82 | 0.450 | 0.898 | 1.661 | 0 | 0 | 0 |
| new-3 | 2.59 | 0.447 | 0.891 | 1.019 | 0 | 0 | 0 |

Median p99: base 0.890 ms, wired 0.891 ms, delta **+0.001 ms** (well inside the 5 ms gate and
2 ms target); p50 medians 0.449 vs 0.450 ms. All runs spoke every chord with lost 0,
not_consumed 0, superseded 0 (`0 chords without a SPEAK in their window`). This is idle K2 only;
K2 under a live plugin/browser-bus fact flood (K2s) was not run in this block.

## Documentation updated

- `docs/adr/0024-fact-sources-contract.md`: core wiring paragraph and measured/open notes.
- `docs/plan/phase-3.md`: ADR-0024 row status and measured/open summary.
- `docs/decisions.md`: one-line 2026-12-21 decision entry.

## Remaining / open items

1. Combined M-14 per-fact p99 budget (3.224 us conservative on loaded host) and a quiet-host
   B-FUSE/M-14 rerun; consider optimizing anchor lookup/writer turn if quiet-host still exceeds
   1 us.
2. Real K2s under a plugin/browser-bus fact flood and M-15 sustained-flood quiet-window behaviour;
   browser-bus (`M23`) registration and Newton remain unconsumed (runtime accepts any
   `FactSourceSpec`; no connector-specific format in core).
3. M-16 full 100k revocation/epoch equivalence through the writer's side table.
4. Loaded-host flaky tests noted above (fact-api slice test, daemon rtkit rlimit test, plugin-host
   trust watch test) are environmental/unrelated and untouched.
5. Full workspace `cargo test` not rerun in this block; touched-crate suites and xtask checks pass.

## Risks / notes

- Bench numbers above are from a loaded host (`powersave`, other agents); wall-clock slice max
  includes OS preemption (1.33 ms), while the p99 wall slice stayed under 6.1 us.
- The M-14 gate sum in the bench is a conservative worst-of-worst across rates/modes, not a
  same-run sum; detailed per-run values are in the JSON.
- Fact-runtime tests and timer/wake behaviour depend on the 1 ms driver; a stalled tokio timer
  delays TTL expiry/wakeup up to one tick (no hot-path blocking).
