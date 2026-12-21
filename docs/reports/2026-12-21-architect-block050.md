# Block 0.5.0 slicing report — More sources (Newton), M19 / ADR-0014

Date: 2026-12-21. Architect. Design record: `docs/adr/0014-second-connector-accesskit.md`
(Proposed r1, 1575 lines, §0–§20). No code changed.

## Inputs checked

- `docs/plan/phase-3.md` M19 (lines 584–595), gates N1/N2 (line 240), file ownership (§6),
  missing-ADR list (line 189: 0014 reserved for the connector).
- `docs/status.md` row **0.5** (line 234), open items (live graph/browser-bus not active; fact
  runtime wired), Phase 4 horizon.
- ADR-0001 §4.1, §5.1 (C-1..C-6, C-5a), §5.7, §11, §16.3 (N-1..N-4); ADR-0022 §2.2 A8, §4;
  ADR-0024 §2.1/§2.6/§2.14; ADR-0016 §2.3; ADR-0025; ADR-0031; ADR-0035; ADR-0005 §7. No ADR-0020
  exists on disk; the connector contract is ADR-0001 §5 + `gorca-connector-api`.
- Code: `gorca-connector-api` (registry `ScopeRegistry`, `AppPort`, `BackendOp/Reply`),
  `gorca-connector-atspi` (`router.rs`, `fetch/mod.rs`, `lib.rs`, `sem_profile.rs`, `proc.rs`,
  `identity_client.rs`, `identity_svc.rs`), `gorca-core` (`runtime.rs` registrar, `fact_runtime.rs`,
  `app_actor/fuse.rs`, `commands/diag.rs`), `gorca-model` (`ids`, `event`, `node`, `role`,
  `geometry`, `redact`, `sem/*`), `gorca-fuse` (`register.rs`, `quirk.rs`), `gorca-fact-api`
  (runtime slot_base), `gorca-config` (`settings.rs`, `load.rs`), `gorca-daemon`
  (`lib.rs`, `main.rs`, `wire_sources.rs`), `gorca-ext-host/manifest.rs`, `gorca-testkit`,
  `xtask/src/deps.rs`.
- **Availability checks run:** `ls refs` → broken symlink, `refs/` absent (offload dropped
  2026-12-19); `grep accesskit Cargo.toml Cargo.lock crates/*/Cargo.toml` → no hits; `.toolchain/cargo/registry/{cache,src}` → no `accesskit*`. Hence contract v1 + adapter seam, no upstream
  dependency in 0.5.

## Key design decisions

1. **Crates:** pure `gorca-sem-accesskit` (contract v1, validation V-1..V-12, diff/events,
   mapping tables, `normalise -> SrcRecord`, `accesskit` profile), concrete
   `gorca-connector-accesskit` (in-process `ChannelSource`, same-uid AF_UNIX `UnixSource` with v1
   JSON framing), extraction `gorca-identity` (shared `/proc` + identity helper; one rule 6 unsafe
   module). No zbus/atspi/wayland/accesskit in the connector; upstream AccessKit later only behind
   an adapter in the connector (§3.7).
2. **Transport/identity:** one connection = one app (pid/start verified via SO_PEERCRED +
   `gorca-identity`), trees = windows; synthetic app root = `AppInfo.root`; `LocalId` interned for
   `(TreeId,NodeId)`, never reused; text runs flattened into container, caret = container + scalar
   offset (N-3); `AccessibleId` optional.
3. **Side-by-side (N-4):** core `ScopeRegistry` arbitration on verified `(pid, start)`;
   `sources.prefer` (`atspi` default, restart) deterministic owner with preemption (AT-SPI
   re-announce path already exists; AccessKit session retries); unidentified apps only from the
   preferred source; one connector owns an app (C-5/C-5b); no node merge in 0.5 (`P1` reserved;
   ADR-0022 A8 node-level fusion deferred).
4. **ADR-0024:** AccessKit is Primary (not `FactSource`; `FactEngine` refuses Primary); seeded as
   `ACCESSKIT_SOURCE` slot 1; explain names connector per app; `SrcRecord` + FUSE unchanged.
5. **Config:** schema 9 `[sources]` (`accesskit=false`, `accesskit_socket=""`,
   `prefer="atspi"`), Base privacy restart; migration 8→9 stamp-only; no keymap/commands/report
   keys; disabled = zero tasks/sockets.
6. **Privacy fail-closed:** X-1/X-5/X-6 through shared pipeline; `ConnectorCaps::
   PRIVATE_WINDOW_DETECTION=false` → core refuses AccessKit ownership of `web_engine != None` apps
   (browsers remain AT-SPI with X-10); no connector logs of text; PR-0 preserved.
7. **Future fact sources:** browser add-on bus (M23) and inference (M24/25) later; live graph
   export is not a fact source (ADR-0035 follow-up); only scripted fixture tests in 0.5.

## Slices (disjoint files; agents; deps; exit)

| Slice | Agent | Owns (paths) | Depends on | Exit |
|---|---|---|---|---|
| **0.5a** pure contract/mapping/model | rust-engineer | `crates/gorca-sem-accesskit/**`; `gorca-model/src/event.rs` (`ConnectorKind::AccessKit`); `gorca-ext-host/src/manifest.rs` (+tests); root `Cargo.toml`; `xtask/src/deps.rs` (NEUTRAL/TOKIO_FREE/rule 14 skeleton) | none | §13.1 tests; full role/state/prop coverage or unmapped list; FUSE acceptance; deps/strings/legacy green |
| **0.5b** identity + connector | rust-engineer | `crates/gorca-identity/**` (moved proc/identity client+srv, unix creds/connect); `gorca-connector-atspi/src/lib.rs` re-exports; daemon identity imports/notify path (minimal); `crates/gorca-connector-accesskit/**`; root `Cargo.toml`; `xtask/src/deps.rs` (CONCRETE, rule 2/14, core-path test) | 0.5a | connector unit/socket tests; C-1..C-6 conformance; identity regression; xtask deps/env clean |
| **0.5c** core dedupe/config/daemon/diag | rust-engineer | `gorca-connector-api/src/{registry,connector,lib}.rs`; `gorca-core/src/{runtime,lib,commands/diag}.rs`; `gorca-config/src/{settings,load,patch,lib}.rs` + v8 fixture; `gorca-daemon/src/{lib,wire_sources,main}.rs` | 0.5a; registry/config parallel to 0.5b; daemon wiring after 0.5b | arbitration table + preemption/AppGone; explain label; schema 9 migration/defaults; daemon start/stop; `/gate` |
| **0.5d** testkit/private session/metrics/docs | test-engineer + tech-writer + reviewer | `gorca-testkit/src/{accesskit,conformance}.rs`; `tests/harness/accesskit/**`; `docs/config-reference.md`; reports | 0.5a–0.5c | N2 spoken once / L1 unchanged; N-1..N-4 matrix; M19-1..M19-12 recorded; review clean; no live session |

Parallelism: 0.5a → (0.5b ∥ 0.5c registry/config) → 0.5c daemon wiring → 0.5d. CF-8: only 0.5c
bumps the schema. Testkit producer lives in 0.5d (0.5b tests use a local in-crate producer).

## Gates / metrics (summary)

M19-1 core dependency isolation (xtask deps + lockfile no accesskit); M19-2 N2 dual exposure
(private session, both preferences and both arrival orders, default owner AT-SPI); M19-3
arbitration cells; M19-4 C-1 < 1 µs p99 / C-2 ≤ deadline+5 ms; M19-5 update apply (10k tree,
≤200 changed nodes p99 ≤ 2 ms; 20k full ≤ 100 ms); M19-6 memory ≤ 32 MiB for 10k tree; M19-7
10k updates/s storm; M19-8 fuzz/malformed 0 panics, close after 3 invalid; M19-9 privacy canary
sweep; M19-10 zero overhead disabled (Δp99 ≤ 0.1 ms); M19-11 schema 9 migration; M19-12 mapping
coverage + text-run churn 0 spurious events.

## Owner questions (ADR-0014 §20)

- **Q-1** confirm schema 9 `[sources]` names/defaults (`accesskit=false`, `accesskit_socket=""`,
  `prefer="atspi"`), Base privacy restart.
- **Q-2** confirm `prefer="atspi"` default and preferred-only rule for unidentified apps.
- **Q-3** confirm `gorca-identity` extraction (move proc/identity helper out of AT-SPI connector;
  one rule 6 unsafe module; notify path from main).
- **Q-4** no speech announcement / no `report.*` key in 0.5 (diagnostics only; optional
  `report.sources` later).
- **Q-5** safe mode disables AccessKit; restart to change `[sources]`; AT-SPI always on in 0.5.

## Notes / risks for orchestrator

- `refs/` absent; Newton facts rely on `docs/reports/2026-10-12-architect-prior-art.md` §3.
- AccessKit socket producer in 0.5 is test-only (same-uid); no live producer exists in a normal
  session, so default-off has zero user impact.
- `gorca-identity` move touches AT-SPI connector/daemon imports; keep re-exports and run the
  identity/env tests to avoid drift.
- Implementers must run `/gate`; 0.5d private-session tests use `/live-test` and never touch the
  live session.
