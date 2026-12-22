# ADR-0014: Second connector and Newton readiness — an AccessKit-tree connector and cross-source dedupe

- **Status:** Accepted (r1, 2026-12-21; accepted 2026-12-22 after Block 0.5.0 implementation and review fixes).
- **Date:** 2026-12-21
- **Deciders:** architect; owner for §20 (Q-1..Q-5)
- **Amends:** ADR-0001 §4.1 (connector-neutral identity: add `ConnectorKind::AccessKit`), §5.1
  (new **C-5b** cross-connector app dedupe), §5.7 (R5 stays "no Newton runtime dependency";
  N-1..N-4 are resolved or scoped by this ADR), §11 (crate layout; dependency rules 1, 2, 10 and
  a new rule 14); ADR-0022 §2.2 **A8** (per-app connector dedupe implemented; node-level fusion of
  two primaries deferred); ADR-0024 §2.14 (M19 row; **no contract change**); ADR-0016 §2.3
  (`sources.*` keys added in schema 9 are Base privacy keys, restart); ADR-0005 §7 (config schema
  9, one migration).
- **Related:** ADR-0002 (X-1..X-11, PR-0, PR-3, TP-1/TP-3), ADR-0004 (ingress coalescer, R-3,
  LazyText), ADR-0007 (text/caret, TU-1, raw scalar offsets), ADR-0010 (catalog; no new strings),
  ADR-0013 (supervision, diagnostics, safe mode), ADR-0025 (`Locate`, `HitTest`, `PointTarget`,
  `ToplevelHint`), ADR-0026 §2.7 (identity helper; PM-5 backend-agnostic, one scope per
  application), ADR-0031 §2.11.1 (verified identity evidence), ADR-0035 (graph seams).
- **Milestone:** M19 (`docs/plan/phase-3.md` lines 584–595), Block 4 / release **0.5.0**
  (`docs/status.md` row 0.5, line 234); acceptance gate **N2** (`docs/plan/phase-3.md` line 240:
  "same synthetic app exposed through AT-SPI and the AccessKit test connector — spoken once; L1
  unchanged with both connectors loaded").
- **Inputs:** `docs/plan/phase-3.md` M19, §6 file ownership, §9 gates N1/N2; `docs/status.md`;
  `docs/config-reference.md`; ADR-0001, ADR-0002, ADR-0005, ADR-0007, ADR-0016, ADR-0022,
  ADR-0024, ADR-0025, ADR-0026, ADR-0031, ADR-0035; tree at 0.4.2. There is **no
  ADR-0020** on disk (the numbers 0012, 0014 and 0020 are reserved); the connector contract is
  ADR-0001 §5 and `crates/gorca-connector-api`. `refs/` is absent (the offload symlink is broken
  since 2026-12-19), so Newton/AccessKit facts are taken from the recorded prior-art analysis
  `docs/reports/2026-10-12-architect-prior-art.md` §3 and from verified repository code, not from
  fresh `refs/` reads. **AccessKit is not a workspace dependency and is not present in the offline
  Cargo registry** (`Cargo.lock` has no `accesskit*`; `.toolchain/cargo/registry` has none), so
  0.5 defines its own versioned tree-update contract and adapter seam (§4, §3.7).

## 0. Changelog

- 2026-12-21: r1, proposed. Block 0.5.0 (M19) design: crates, internal tree-update contract v1,
  identity mapping, model mapping, ADR-0024 conformance, N-4 dedupe in the core registrar, privacy
  fail-closed rules, `[sources]` schema 9, tests, slices 0.5a–0.5d. No code change.
- 2026-12-22: Accepted after Block 0.5.0 implementation, M19 gates and the 0.5.0 review fixes.

## 1. Context

### 1.1 What exists today (0.4.2)

- **Connector boundary.** `gorca-connector-api` defines the message-based `Connector` trait,
  `ConnectorCtx`, `AppRegistrar`, `AppPort`, `BackendRequest`/`BackendOp`/`BackendReply`, and the
  core-side `ScopeRegistry` that enforces C-5 ("each app scope is owned by exactly one connector")
  keyed by `(connector, ScopeKey)` (`crates/gorca-connector-api/src/registry.rs:62-150`;
  `crates/gorca-connector-api/src/connector.rs:36-45`). `AppPort::push` is O(1) and never blocks;
  snapshots and lifecycles go through a separate bounded `AppControl` queue of 64
  (`crates/gorca-connector-api/src/port.rs:17-80`).
- **Identity model.** `NodeKey = (AppId { connector, serial }, LocalId(u64))`, `AppId` never reused
  in a process lifetime (ADR-0001 §4.1, `crates/gorca-model/src/ids.rs:11-35`). `AppInfo` carries
  `toolkit`, `app_name`, `pid`, `connector_kind` (`Atspi | Newton | Fake`), `verified_shell`,
  `exe`, `evidence: IdentityEvidence`, `same_uid`, `dump_complete`, `web_engine`, `root`,
  `sem_tables`, text/edit quirks (`crates/gorca-model/src/event.rs:146-248`). The AT-SPI connector
  announces a **provisional** `AppInfo` at once (toolkit `"unknown"`, `evidence: Unknown`,
  `same_uid: true` — `crates/gorca-connector-atspi/src/events/router.rs:609-643`), then sends
  `AppLifecycle::Appeared(info)` with the verified evidence and toolkit
  (`crates/gorca-connector-atspi/src/fetch/mod.rs:636-673`). Process identity beyond the pid
  `(pid, start ticks)`, verified executable `/proc/<pid>/exe`, snap/flatpak evidence and the
  identity helper (private-user-namespace mode) live in
  `crates/gorca-connector-atspi/src/{proc.rs,identity_client.rs,identity_svc.rs}` and are wired by
  the daemon (`crates/gorca-daemon/src/main.rs:79,88`, `crates/gorca-daemon/src/lib.rs:712`).
  `gorca-ext-host/src/manifest.rs:49-54` maps `ConnectorKind` to extension matcher strings.
- **Model and fusion.** `Role` is a superset of AT-SPI/ARIA/AccessKit roles
  (`crates/gorca-model/src/role.rs:1-6`); `StateSet`, `Ifaces` and `PropMask` (including
  `ACCESSIBLE_ID`) are in `crates/gorca-model/src/node.rs`; `Rect` is `i32` screen/toplevel space
  (`crates/gorca-model/src/geometry.rs:5-30`). `SrcRecord` and `Semantics` live in
  `crates/gorca-model/src/sem/`; `FUSE` runs only in the node's writer (SM-8); each app actor builds
  its `Profile` with primary slot `P0` only (`crates/gorca-core/src/app_actor/fuse.rs:380-400`);
  `MAX_PRIMARIES = 2` with `PrimarySlot::{P0,P1}` exists (`crates/gorca-fuse/src/register.rs:17-34`)
  and `PI` tables name sources only as `p0`/`p1` (`crates/gorca-fuse/src/quirk.rs:173-184`). The
  AT-SPI normaliser `gorca-sem-atspi` alone builds `SrcRecord` from raw AT-SPI values (rule 10 in
  `xtask/src/deps.rs`).
- **Fact runtime (ADR-0024, M23-0).** `gorca-fact-api` carries the non-primary `FactSource` /
  `FactPort` / scope router / TTL / state runtime; `gorca-core/src/fact_runtime.rs` wires one
  process-wide `FactEngine`, and daemon `wire_sources.rs` seeds the AT-SPI **primary** at
  `SourceId { slot: 0, generation: 0 }`. `FactEngine::ensure_source` explicitly refuses
  `SourceClass::Primary` (`crates/gorca-core/src/fact_runtime.rs:781-791`,
  `RuntimeError::PrimaryNotSupported`): a primary source does **not** implement `FactSource`; it
  owns its transport and emits `SrcRecord`s with its `NodeKey`s. Non-primary runtime slots start at
  `slot_base = 0x8000` (`crates/gorca-fact-api/src/runtime.rs:60-77`); slot 1 is free for a second
  primary registration in `SourceDirectory`. `explain` currently labels every fused entry with the
  hard-coded `ATSPI_SOURCE` (`crates/gorca-core/src/commands/diag.rs:45,108-119,398`).
- **AT-SPI connector and recovery.** The AT-SPI connector (`crates/gorca-connector-atspi`) is the
  only concrete connector; the daemon supervises it with backoff and a fixed `ConnectorId(1)`
  (`crates/gorca-daemon/src/lib.rs:368-397,917`). Its raw drain notices a closed ingress
  (`IngressSender::is_closed`, `crates/gorca-ingress/src/coalesce.rs:798-812`) and the router
  re-announces the app on its next event via a backoff path
  (`crates/gorca-connector-atspi/src/events/router.rs:836-864`). This recovery path already gives
  core-side preemption of an AT-SPI app a clean recovery mechanism (§8.3).
- **Config.** Schema 8 (`SCHEMA = 8`, `crates/gorca-config/src/settings.rs:10`), one row per key
  (`SETTINGS`, `:2059`), `row`/`row_since`/`row_restart` (`:2015-2055`), `classify` default-deny
  (`:1917-2000`), comment-preserving migration chain `MIGRATIONS` 1→8
  (`crates/gorca-config/src/load.rs:75-86`), `docs/config-reference.md` schema 8. `[plugins]` is
  read once at startup (`docs/config-reference.md:226-237`); `[braille]` is schema 8 and Live.
  ADR-0016 §2.3 already reserves `sources.*` as privacy keys, never vendor-set
  (`docs/adr/0016-profiles.md:149,268`), and ADR-0016 §2.3 `classify` treats unknown sections as
  Base + private.
- **Dependency rules.** `xtask/src/deps.rs` rule 1 keeps neutral crates free of `accesskit*`
  (already listed, `:175-184`), rule 3 keeps concrete `gorca-connector-*` out of `gorca-core`,
  rule 10 confines `gorca-sem-atspi` to the AT-SPI crates, rule 13 confines pure seams, and rule 6
  requires an explicit `unsafe_code` exception per crate (workspace lints deny `unsafe_code`).
- **Tests.** `gorca-testkit` has connector/source conformance (C-1..C-6, `conformance.rs`),
  `FakeConnector`, `FakeDocSource`, `FakeFactSource` and the pure fact conformance kit
  (`fact_conformance.rs`). Private-session tests use `tests/harness/run-isolated.sh` and the
  `/live-test` rules; no test touches the live session.
- **No AccessKit.** The workspace has no `accesskit` dependency (`Cargo.toml`, `Cargo.lock`); the
  offline registry under `.toolchain/cargo/registry` contains no `accesskit*` crate; `refs/accesskit`
  is unavailable.

### 1.2 Newton / AccessKit facts (recorded prior art, `refs/` absent)

From `docs/reports/2026-10-12-architect-prior-art.md` §3 (June 2024 Newton prototype, last
activity 2024-06-29):

- Transport: a staging Wayland protocol app→Mutter (`wp_a11y_*_v1`, updates tied to
  `wl_surface.commit`, at most one fd per commit) and D-Bus on the session bus Mutter→AT
  (`org.freedesktop.a11y.Manager`: `RequestSurfaceUpdates`, `DoAction(fd)`, `GrabKeyboard`,
  `SetKeyGrabs`, signals `KeyboardFocusChanged`, `PointerMoved`, `SurfaceDestroyed`, `KeyEvent`;
  AT exports `UpdateSink.Update(h fd)`). Payload: `serde_json` of AccessKit 0.16 `TreeUpdate` over a
  pipe fd; the XML says "TODO: Finalize the serialization format".
- **No security**: no sender checks, `KeyEvent` is a broadcast signal visible to any session-bus
  client, any client may call `GrabKeyboard`; key snooping only in the native backend → **N-1**.
- **Version drift**: Newton pins AccessKit 0.16 / `accesskit_consumer` 0.24; current (2026-10-12
  snapshot) is 0.25.1 / 0.39.1. Breaking changes since 0.16: `NodeBuilder`→`Node`,
  `InlineTextBox`→`TextRun`, `name`→`label`, `Action::Default`→`Click`, multi-tree `tree_id`,
  `ActionRequest` carries `target_tree`/`target_node`, `word_lengths`→`word_starts`; current serde
  uses `deny_unknown_fields` and camelCase, so 0.16 JSON does not deserialize into 0.25 → **N-2**.
- **Identity**: consumer unit is a surface (`u32`), no pid and no app id; node ids are `u64` unique
  per tree; GTK text-run node ids are `(layout_id << 32) | start_usv_offset` and change whenever
  earlier text changes length → **N-3** (never use text runs as cursor keys; anchor to container +
  offset) and **N-4** (no app identity → no dedupe; extensions cannot match by app name).
- **Robustness**: `accesskit_consumer::Tree::update_and_process_changes` panics on invalid updates;
  `accesskit_atspi_common` diffs the **whole document** text on every update (O(document)); node
  removal is implicit (a node is gone when no parent lists it); actions are fire-and-forget with no
  reply/ack; GTK handles `DEFAULT`, `FOCUS`, `SET_TEXT_SELECTION`, scroll is a TODO.
- **Semantics**: AccessKit has tri-state enums but computes accessible names consumer-side and has
  no `NameFrom`; `Toggled` maps to `Check` or `Press` by role; its role set (~180 values, ADR-0022
  §4) needs a mapping table with an explicit unmapped list.

### 1.3 Requirements

From local-project-instructions.md, ADR-0001, ADR-0022/0024 and the M19 scope:

- **R-1 Core is backend-agnostic.** Core never imports a connector type (I-2, FS-1); AT-SPI2 and
  Newton (Wayland-native, AccessKit-based) connectors must run side by side; `cargo xtask deps`
  proves no core dependency on a connector.
- **R-2 Second connector.** A crate that consumes AccessKit `TreeUpdate`s (current AccessKit
  semantics, not Newton's stale 0.16 JSON) from an in-process test source and from a local socket
  fed by a test producer; loader-enabled beside AT-SPI from config; identity mapping per N-3;
  dedupe policy per N-4; no live Newton dependency (R5).
- **R-3 Never block / deadlines / storms.** Every request has a deadline; per-app isolation; push,
  coalescing and cancellation per ADR-0001/ADR-0004; a misbehaving producer degrades only its own
  app.
- **R-4 Privacy fail-closed.** X-1, X-5, X-6, X-10, X-11 apply; passwords/private windows never
  leak into logs/diagnostics; secret content is masked at the shared sinks (PR-0 keeps output
  unfiltered).
- **R-5 ADR-0024 conformance.** A primary source produces `SrcRecord`s through one normaliser per
  family, owns existence via `NodeKey`s, never writes effective semantics; non-primary sources keep
  `FactSource`/`FactPort`. Capability flags are declared, not inferred by the core.
- **R-6 Config without surprise.** Schema 8 → 9 only if needed; defaults off; restart semantics
  explicit; no keymap/command/report bloat unless justified.
- **R-7 Testable without the live session.** Fake producer + socket tests, private-session
  dual-exposure test (N2), conformance-kit reuse, deps proof; no D-Bus in socket tests.

### 1.4 Scope and non-goals

**In scope (0.5.0):** `gorca-sem-accesskit` (pure contract, validation/diff, mapping, tables,
normaliser), `gorca-connector-accesskit` (in-process + AF_UNIX transports, session handling, local
query answering, actions), shared identity extraction `gorca-identity`, core cross-connector
dedupe/arbitration, schema 9 `[sources]`, daemon lifecycle, diagnostics/explain, fake producer and
tests. **Out of scope:** live Newton (`refs/newton` Mutter branch, Wayland protocol, D-Bus
`org.freedesktop.a11y.Manager`, `KeyEvent` input source), browser add-on bus (M23), inference
(M24/M25), node-level fusion of two primaries, a per-app source UI, new speech announcements.

## 2. Decision (summary)

1. **Two new crates plus one extraction.** Pure `gorca-sem-accesskit` (contract v1, validation,
   tree state/diff, role/state/property/value/bounds mapping to `Role`/`StateSet`/`SrcRecord`,
   source-profile tables) and concrete `gorca-connector-accesskit` (transports, sessions, local
   query answering, `Connector` implementation). The verified process-identity code moves from
   `gorca-connector-atspi` into a shared neutral `gorca-identity` crate (re-exported by the AT-SPI
   cursor for compatibility) so both connectors establish the same `(pid, start)` identity.
   **No upstream `accesskit` dependency in 0.5**; an adapter seam is defined (§3.7).
2. **Internal tree-update contract v1** (§4) is the stable seam: trees, node id `(tree_id,
   node_id)`, complete node records (role, states, label, description, value, bounds, children,
   actions, text container, properties), updates as full node records + implicit removal, no text
   run ids. JSON over AF_UNIX v1 framing for the test socket; in-process `ChannelSource` for unit
   tests; future Newton transport is another `TreeUpdateSource` (no core change).
3. **Identity mapping (N-3)** (§5): `LocalId` is an interned key for `(tree_id, node_id)` with a
   generation bump on reuse; a connector-owned synthetic application root is the `AppInfo.root`;
   text runs are flattened into the **text container** node and cursors/caret are anchored to
   `(container NodeKey, scalar offset)`; `AccessibleId` is carried only when the source provides an
   author id.
4. **Mapping and capabilities** (§6): explicit tables for the contract role/state/property set with
   an unmapped list; `SemRole`/group mapping through one normaliser producing `SrcRecord`; the
   `accesskit` source-profile bundle; capability flags declared by the connector
   (`full_update`, `incremental`, `bounds`, `actions`, `text`, `value`, `selection`, `live`,
   `accessible_id`, `private_window_detection = false`); unknown role → `Role::Unknown` plus raw
   attribute (C-4). Local answers for every `BackendOp`; actions are fire-and-forget frames.
5. **ADR-0024 conformance** (§7): AccessKit is a **Primary** source; it does not implement
   `FactSource` or use `FactPort` (the runtime refuses Primary). It is seeded in `SourceDirectory`
   as `ACCESSKIT_SOURCE` (slot 1, generation 0, name `accesskit`) when enabled; `explain` names the
   owning connector's primary source per app. All primary-source invariants and conformance checks
   apply.
6. **Side-by-side dedupe (N-4)** (§8): core-side arbitration in `ScopeRegistry`: a verified
   `ProcessIdentity { pid, start }` (same-uid) matches an app across connectors; `sources.prefer`
   (`atspi` default, `accesskit` opt-in) picks the owner; the preferred source always wins
   regardless of arrival order (the later preferred announce **preempts** the lower one); an app
   with no verified identity can be owned only by the preferred source; one connector owns an app
   (C-5 preserved, new C-5b). No node merge in 0.5 (one primary per app actor, `P0`; `P1` stays
   reserved; ADR-0022 A8 node-level exact-key fusion deferred). No double speech.
7. **Privacy** (§9): AccessKit maps password roles/states and populates the same `AppInfo` identity
   fields, so X-1/X-5/X-6 work through the shared pipeline; the connector never logs text and
   redacts diagnostics; `PRIVATE_WINDOW_DETECTION` is declared false in 0.5 and the core refuses
   AccessKit ownership of an app with a claimed web engine (`web_engine != None`) — browsers stay
   on AT-SPI where X-10 exists. Same-uid AF_UNIX socket only, mode 0600 in a 0700 dir, no key
   events, no D-Bus, no network.
8. **Config schema 9** (§10): `[sources]` with `accesskit = false`,
   `accesskit_socket = ""` (`$XDG_RUNTIME_DIR/gorca/accesskit.sock`), `prefer = "atspi"`; all Base
   privacy keys, restart-to-apply, migration 8→9 stamp-only; disabled means no task, no socket, no
   cost. No new keymap commands, no `report.*` keys, no catalog strings.
9. **Slices 0.5a–0.5d** (§14): pure model/mapping → identity + connector → core/config/daemon →
   testkit/private-session/tests/docs. `cargo xtask deps` gains rule 14 and an assertion that
   `gorca-core` has no path to `accesskit*` or `gorca-connector-accesskit`.

## 3. Crate boundaries and workspace rules

### 3.1 Crates

| Crate | Kind | New/changed | Depends on (production) | Responsibility |
|---|---|---|---|---|
| `gorca-sem-accesskit` | pure, tokio-free, transport-neutral | **new** | `gorca-model` only | Contract v1 types, validation, tree state/diff/event derivation, identity interning rules (pure helper), text flattening, role/state/property tables, `normalise -> SrcRecord`, `accesskit` source-profile tables, golden fixtures and pure tests |
| `gorca-connector-accesskit` | concrete connector | **new** | `gorca-connector-api`, `gorca-model`, `gorca-rt`, `gorca-output-api` (for `PointTarget`/`ToplevelHint`), `gorca-sem-accesskit`, `gorca-identity`, `tokio`, `serde`/`serde_json`, `thiserror`, `tracing`, `smallvec` | `Connector` impl, `TreeUpdateSource` transports (in-process channel, AF_UNIX listener), v1 frame codec, per-connection sessions, identity/`AppInfo` assembly, local query engine over the tree, action frames, counters; no zbus, no atspi, no wayland, no `accesskit*` in 0.5 |
| `gorca-identity` | neutral, tokio-free | **new** (moved from `gorca-connector-atspi`) | `gorca-model`, `libc` (one `unsafe` module, rule 6 exception) | `proc.rs` `(pid, start)`, verified executable/snap/flatpak/desktop evidence, `same_uid`; identity helper protocol/server/client and its Unix socket helpers (`peer_cred`, `connect_unix_timeout`) |
| `gorca-connector-api` | neutral | **changed** | existing | `ConnectorKind::AccessKit` comes from the model; add `ProcessIdentity`, `AppIdentity`, `ConnectorCaps`, `SourcePreference`, `RegisterOutcome`; `AppRegistrar::announce` and `ScopeRegistry::register` take identity + info; cross-connector arbitration (§8) |
| `gorca-model` | neutral | **changed** | existing | `ConnectorKind::AccessKit` variant (`crates/gorca-model/src/event.rs:146`); no `AppInfo` field additions |
| `gorca-ext-host` | host | **changed** | existing | `connector_name` maps `AccessKit => "accesskit"` (`src/manifest.rs:49-54`); manifest tests |
| `gorca-fuse` | pure | **unchanged** | — | `P0`/`P1` and `p0`/`p1` PI names stay as they are; no new slot semantics |
| `gorca-core` | core | **changed** | existing | Registrar preemption/retirement, source preference from `CoreConfig`, `ACCESSKIT_SOURCE`/`SourceDirectory`, explain source label, `ConnectorCaps::PRIVATE_WINDOW_DETECTION` guard; **never** depends on a connector or `gorca-sem-accesskit` |
| `gorca-config` | pure | **changed** | existing | Schema 9 `[sources]` section, `SourcesSettings`, rows, `classify`, migration 8→9 |
| `gorca-daemon` | wiring | **changed** | existing + `gorca-connector-accesskit` | Start/supervise the AccessKit connector when `sources.accesskit = true`; resolve socket path from `XDG_RUNTIME_DIR` in `main`/daemon (rule 8); seed `ACCESSKIT_SOURCE` when enabled |
| `gorca-testkit` | test-only | **changed** | existing | Fake AccessKit producer (in-process + socket), conformance runner wiring, dual-exposure helpers |

### 3.2 `gorca-sem-accesskit` (pure)

- One normaliser per family (SM-4, ADR-0022 §2.2): `normalise(&NodeView) -> SrcRecord` is the only
  function that builds `SrcRecord` from AccessKit values; the core never sees AccessKit types.
- No I/O, no tokio, no serde, no transport. Tables are data in the crate (`role_table`, `state_table`,
  `property_table`, `quirks/`), validated by tests; the source-profile bundle is exposed as a
  `SemTables`-compatible bundle text (`profile = "accesskit"`, no AT-SPI quirk rows, PI default
  `["p0"]`) so `FUSE` runs unchanged.
- Public surface sketch:

```rust
// contract (v1): transport and adapter boundary
pub struct TreeId(pub u64);
pub struct NodeId(pub u64);
pub struct TreeUpdate { pub tree: Option<TreeInfo>, pub nodes: Vec<NodeUpdate>,
                        pub focus: Option<NodeId>, pub removed: Vec<NodeId> }
pub struct TreeInfo { pub id: TreeId, pub root: NodeId, pub app_name: Option<String>,
                      pub toolkit: Option<String>, pub window: Option<WindowInfo>,
                      pub scale: Option<f64>, pub full: bool }
pub struct NodeUpdate { pub id: NodeId, pub role: String, pub states: u64,
                        pub label: Option<String>, pub description: Option<String>,
                        pub value: Option<ValueData>, pub bounds: Option<RectF>,
                        pub children: Vec<NodeId>, pub actions: Vec<String>,
                        pub text: Option<TextData>, pub props: NodeProps,
                        pub accessible_id: Option<String> }
// state machine / validation (pure)
pub fn validate(prev: &TreeState, u: &TreeUpdate, lim: &Limits) -> Result<Applied, UpdateError>;
// mapping / record
pub fn role_of(raw: &str) -> (Role, SemRole, bool /*unmapped*/);
pub fn normalise(node: &NodeView, ...) -> SrcRecord;
pub fn profile_tables() -> SemTables;
```

- `gorca-sem-accesskit` is the only crate other than the connector that may implement the
  AccessKit contract; upstream `accesskit*` types, when added, are confined to an adapter module in
  `gorca-connector-accesskit` (§3.7) and never appear in `gorca-sem-accesskit`.

### 3.3 `gorca-connector-accesskit`

Modules: `contract` codec (JSON v1), `transport` (`TreeUpdateSource`, `ChannelSource`,
`UnixSource`), `session` (per connection: handshake, frame loop, apply/diff, snapshot batches,
events, action writer), `query` (local `BackendOp` answering over the tree state), `identity`
(peer verification + `AppInfo` construction), `map` (uses `gorca-sem-accesskit`), `connector`
(`Connector::run`, accept loop, supervision of sessions). No D-Bus, no zbus, no atspi, no wayland,
no `accesskit*` in 0.5. A test producer binary or testkit library may be added in `gorca-testkit`
(0.5d), not in the production connector.

### 3.4 `gorca-identity` extraction

Security-critical identity logic must have one implementation for both connectors:

- Move `proc.rs`, `identity_client.rs`, `identity_svc.rs` from
  `crates/gorca-connector-atspi/src/` into `crates/gorca-identity/src/`; keep
  `pub use gorca_identity::…` re-exports in `gorca-connector-atspi/src/lib.rs` so existing
  `gorca_connector_atspi::{run_identity_helper, configure_identity, IdentityConfig, …}` callers in
  `crates/gorca-daemon/src/main.rs` and `lib.rs` keep working (optionally switch daemon imports to
  `gorca_identity`).
- Replace the two uses of `gorca_dbus::{peer_pid, connect_unix_timeout}` in the identity helper
  client/server with `gorca-identity`'s own `unix` module (moved from `crates/gorca-dbus/src/socket.rs`
  or re-exported there), so `gorca-identity` has **no** zbus dependency. This adds one small
  `unsafe` module (`SO_PEERCRED` `getsockopt`, non-blocking `connect`) under the existing rule 6
  exception pattern of `gorca-dbus`; `gorca-dbus` may re-export the helpers to avoid duplication.
- Keep rule 8: no non-test `std::env` reads in `gorca-identity`. `run_identity_helper` receives
  the notify-socket path from the daemon's `main` (which already reads the environment) instead of
  reading `NOTIFY_SOCKET` itself.
- `ProcInfo` gains `same_uid: bool` (computed in the blocking `/proc` read) and
  `ProcessIdentity { pid, start }` is derived only when `same_uid` is true. `verified_evidence`
  stays the one source of `IdentityEvidence`.
- Add `gorca-identity` to `NEUTRAL` and `TOKIO_FREE` in `xtask/src/deps.rs`.

### 3.5 Model and connector-API additions

```rust
// gorca-model::event
pub enum ConnectorKind { Atspi, Newton, AccessKit, Fake }

// gorca-connector-api
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ProcessIdentity { pub pid: u32, pub start: u64 } // same-uid verified
bitflags! {
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
    pub struct ConnectorCaps: u8 {
        /// The owning connector (or a doc source attached to it) detects private/incognito
        /// windows (X-10) for apps with web_engine != None.
        const PRIVATE_WINDOW_DETECTION = 1 << 0;
    }
}
pub struct AppIdentity { pub process: Option<ProcessIdentity>, pub caps: ConnectorCaps }
pub enum SourcePreference { Atspi, AccessKit }        // default Atspi
pub struct Registered { pub channel: AppChannel, pub preempted: Vec<AppId> }
// AppRegistrar::announce(scope, info, identity, deadline) -> Result<AppPort, RegistrarError>
// ScopeRegistry::new(budget, preference); register(connector, scope, &info, &identity, cfg)
//   -> Result<Registered, RegistrarError>
```

- `AppInfo` is **not** expanded (46 constructors across crates); identity and caps travel beside
  it in `Announce`/`register` and are stored in the runtime's per-app metadata for diagnostics.
  `ConnectorKind::AccessKit` is the only model enum change; the reserved `Newton` variant remains
  for a future Newton transport (which would reuse `gorca-sem-accesskit`).
- `RegistrarError` gains `Deduplicated { preferred: ConnectorKind }` (the caller backs off and
  retries; never cached as a permanent refusal) and `Refused { reason: RefusalReason }` for the
  policy guards (`UnverifiedNonPreferred`, `WebAppWithoutPrivateDetection`). Existing `Duplicate`
  (same scope) and `Full/Timeout/Closed` are unchanged.
- `ScopeRegistry` keeps C-5 (one owner per scope, serials never reused) and adds C-5b (§8).

### 3.6 `xtask` dependency rules

- Rule 1 already bans `accesskit*` from every `NEUTRAL` crate; add `gorca-sem-accesskit` and
  `gorca-identity` to `NEUTRAL`, and `gorca-sem-accesskit`, `gorca-identity` to `TOKIO_FREE`
  (`gorca-identity` is std-thread only; `gorca-sem-accesskit` is pure).
- Rule 2/10 extensions: only `gorca-connector-accesskit` may depend directly on `accesskit*`
  (when it is added later), and only `gorca-connector-accesskit` may depend on
  `gorca-sem-accesskit` (new rule 14, mirrored on rule 10 for `gorca-sem-atspi`).
- `CONCRETE` gains `gorca-connector-accesskit` (only `gorca-daemon` wires it).
- Rule 3 (`core_forbidden`) already excludes `gorca-connector-*` and `gorca-source-*`; add a test
  to `deps.rs` asserting `gorca-core` has no path to `gorca-connector-accesskit`,
  `gorca-sem-accesskit`, `gorca-identity` or any `accesskit*` package. `cargo xtask deps` is the
  proof for M19 ("the core imports no connector types").
- `docs/config-reference.md`, `Cargo.toml` workspace members/dependencies, and `xtask/src/deps.rs`
  are edited in the slices named in §14; no other crate may gain a dependency on the new crates.

### 3.7 Adding upstream AccessKit later (requirements)

AccessKit is intentionally **not** a dependency in 0.5. When it is added (Newton era or a test
adapter), these are the requirements; nothing in this ADR blocks on them:

1. **Pin and isolate.** Add an exact `accesskit` version (e.g. `=0.25.x`) to
   `gorca-connector-accesskit` (or a small `gorca-accesskit-adapter` crate if the adapter grows);
   licence review and offline/vendored availability for CI; add to `MAY_USE_ACCESSKIT`. Never in a
   neutral crate or in `gorca-sem-accesskit`.
2. **Adapter, not direct consumption.** One module converts `accesskit::{TreeUpdate, Node, Tree,
   Role, States, Action, …}` into contract v1 types. Decode versioned wire bytes explicitly; do not
   deserialize 0.16 JSON into 0.25 types (`deny_unknown_fields`, camelCase; §1.2). Do not call
   `accesskit_consumer::Tree::update_and_process_changes` on untrusted input without validation:
   it panics on invalid updates and its atspi-common text diff is O(document). If it is used at
   all, it runs behind `catch_unwind` in a dedicated task and only after contract validation; the
   v1 contract's own validation/diff is the default.
3. **Map the enum drift once.** Convert role/state/action enum variants to contract v1 names/codes
   in the adapter; the normaliser and tests stay on contract v1. Record any new upstream enum
   variant in the adapter's mapping test and the unmapped-role list.
4. **Keep the seam tested.** Contract v1 golden fixtures and the adapter's conversion tests must
   produce identical `NodeUpdate`/`SrcRecord` output for the same tree; a version bump requires
   re-running the mapping coverage and fuzz tests.

## 4. Internal tree-update contract v1

### 4.1 Design rule

The contract is **ours**, versioned, and independent of any AccessKit crate version. It captures the
semantic content of a current AccessKit `TreeUpdate` (full and incremental tree snapshots with
implicit removals, focus, semantics, geometry, actions, text) while fixing the things AccessKit
leaves unstable or unsafe: wire format, validation, text representation and identity. The upstream
adapter (§3.7) is thin and replaceable; the socket test producer speaks contract v1 directly.

### 4.2 Contract shapes (sketch)

```rust
pub struct TreeUpdate {
    pub tree: Option<TreeInfo>,   // required on first update of a tree; may repeat metadata
    pub nodes: Vec<NodeUpdate>,   // complete current record for every added or changed node
    pub focus: Option<NodeId>,    // Some = this tree's focused node; None = this tree has none
    pub removed: Vec<NodeId>,     // optional early tombstone; unreachable nodes are removed too
}
pub struct TreeInfo {
    pub id: TreeId,               // producer-local, unique while the tree lives
    pub root: NodeId,             // must be present in `nodes` (first update) or known
    pub app_name: Option<String>, // self-reported claim (untrusted; display/privacy matcher only)
    pub toolkit: Option<String>,  // self-reported claim (profile hint; web_engine hint)
    pub window: Option<WindowInfo>, // toplevel geometry for bounds/Locate/pointer
    pub scale: Option<f64>,       // physical px per logical px; default 1.0; finite > 0
    pub full: bool,               // true: `nodes` is a complete tree; unreferenced nodes removed
}
pub struct WindowInfo {
    pub title: String,            // untrusted
    pub origin: (f64, f64),       // global logical px, top-left of the window
    pub size: (f64, f64),         // logical px
    pub active: bool,             // toplevel is the active window (if known)
}
pub struct RectF { pub x: f64, pub y: f64, pub w: f64, pub h: f64 } // physical px, tree-local
pub enum ValueData { Range { current: f64, min: f64, max: f64, step: Option<f64> }, Text(String) }
pub struct TextData {
    pub value: String,            // UTF-8; offsets below are Unicode scalar (TU-1)
    pub word_starts: Option<Vec<u32>>,
    pub caret: Option<u32>,
    pub selections: Vec<Range<u32>>,
    pub lines: Option<Vec<TextLine>>, // optional geometry for VisibleLines/Locate(offset)
}
pub struct NodeUpdate {
    pub id: NodeId,
    pub role: String,             // canonical contract role name (e.g. "button", "check_box")
    pub states: u64,              // contract state bits; absent bit is false (complete record)
    pub label: Option<String>,    // accessible name as the source computed it (no accname in core)
    pub description: Option<String>,
    pub value: Option<ValueData>,
    pub bounds: Option<RectF>,
    pub children: Vec<NodeId>,    // complete ordered child list (may be empty)
    pub actions: Vec<String>,     // canonical verbs: "click","focus","blur","expand","collapse",
                                  // "increment","decrement","scroll_into_view","set_value",
                                  // "set_text_selection","show_context_menu","custom:<name>"
    pub text: Option<TextData>,   // present on a text container; text runs are never nodes
    pub props: NodeProps,         // orientation, level, pos_in_set/set_size, grid, sort, live,
                                  // current, invalid, has_popup, toggled/expanded tri-states,
                                  // keyshortcuts, placeholder, role_description
    pub accessible_id: Option<String>, // author-provided DOM/HTML id when the source has one
}
```

`NodeProps` fields are optional; an absent property is **Unknown**, not false. String fields are
capped at admission: label/name 1 KiB (ADR-0024 `MAX_PAGE_STRING`), description 1 KiB, value text
1 KiB, role_description 64 bytes, `accessible_id` 256 bytes, role/action names 64 bytes; oversize
strings are truncated at a char boundary and counted (`truncated_strings`), not rejected (M-6).

Contract state bits (v1) are a closed `u64` mask: `FOCUSED`, `FOCUSABLE`, `DISABLED`, `HIDDEN`,
`SELECTED`, `TOGGLED` (on/off/mixed carries a tri-state in `props.toggled` or a `MIXED` bit),
`EXPANDED`, `COLLAPSED`, `READ_ONLY`, `REQUIRED`, `INVALID`, `BUSY`, `MODAL`, `MULTILINE`,
`HAS_POPUP`, `ACTIVE`, `VISITED`, `OFFSCREEN`. Unknown bits are ignored and counted
(`unknown_state_bits`), so a newer producer remains forward-compatible.

### 4.3 Validation (pure, `gorca-sem-accesskit::validate`)

All input is untrusted (C-6; app-supplied data may be malformed or hostile). Validation is total
and never panics; a violation rejects the **frame** (not the process):

- **V-1** Frame/size: frame bytes ≤ 64 MiB, decoded nodes ≤ `MAX_UPDATE_NODES` (e.g. 200 000), total
  nodes per tree ≤ `MAX_TREE_NODES` (e.g. 500 000), depth ≤ 512. Caps are fixed constants counted
  in diagnostics (no user step/time caps; they are memory bounds, as for AT-SPI dumps).
- **V-2** Tree metadata: the first update of a `TreeId` must carry `tree` with `root`; `TreeId` must
  not equal a reserved value (0 is reserved for the synthetic app root); `scale` finite > 0 and
  bounded (0.1..=16); `WindowInfo` numbers finite, size ≥ 0, size/origin within ±1e7.
- **V-3** Node ids: no duplicate `id` in one update; every child id is either in the update or
  already a live node of the same tree; a single parent per node (no node appears in two child lists
  unless the same list duplicate is rejected); `children` contains no self-reference.
- **V-4** Acyclicity: reachability from `root` over the post-update child lists must be a tree; any
  cycle rejects the frame. Nodes not reachable from `root` are removed (implicit removal, as in
  AccessKit; `removed` is an optimization only).
- **V-5** Root and focus: `root` must exist after applying the update; `focus` if present must be a
  live node of the tree; `focus` may name any descendant. `focus` absent (`None`) means this tree
  has no focus; the app's focus is the focused tree's focus (§5.1).
- **V-6** Geometry: `RectF` numbers finite; negative width/height, NaN/inf or magnitude > 2^30 make
  the bounds **Absent** (counted `bad_bounds`), never a panic or a clamped fake rectangle. Bounds
  are physical px relative to the tree root; convert to gorca logical `Rect` with `scale`
  (§6.4), rounding to nearest, saturating at `i32`/`u32` bounds.
- **V-7** Text: `value` UTF-8 (valid by JSON); offsets (caret, selection, word_starts, line ranges)
  must be ≤ scalar length; out-of-range offsets are clamped (T-3) and counted, never rejected (a
  stale caret must not drop a whole update). Selections sorted/non-overlapping after clamping;
  malformed selections dropped and counted.
- **V-8** Actions/roles: unknown action strings kept only as `custom:` for diagnostics, never
  executed; role names unknown to the table are accepted as `Role::Unknown` + raw attribute (C-4),
  counted (`unmapped_roles`) and listed by the coverage test.
- **V-9** `NodeUpdate` replaces the node's complete record; fields absent in the new record clear
  the old value (the producer must send complete records for changed nodes). Partial updates are a
  protocol error: if a node only changes bounds, the producer sends the whole node.
- **V-10** Invalid frame handling: drop the frame, count `protocol_errors`, mark the tree
  `needs_resync`; the next valid full update (`tree.full = true` or a new `TreeId`) resyncs. After
  **3 consecutive invalid frames** close the session (AppLifecycle Gone, close socket). Invalid
  frames never affect other sessions or the core.
- **V-11** A `TreeInfo.id` change for the same producer session: the old tree is removed (all its
  nodes tombstoned) and the new tree starts; a producer may hold several trees (surfaces).
- **V-12** No panics: all decoding and validation returns `Result`; `gorca-sem-accesskit` has no
  `unwrap()`/`expect()` in non-test code (workspace lint), and the connector wraps per-frame apply
  in `catch_unwind` as a second line of defence, dropping the session on a caught panic (C-6).

### 4.4 Diff and event derivation

AccessKit events are derived by diffing the previous tree state against the new one (never by
trusting a producer-supplied event list). `gorca-sem-accesskit::validate` returns a list of
`Applied` deltas; the connector turns them into `NodeSnapshot`s and `NodeEvent`s:

| Change | Derived core output |
|---|---|
| Tree first seen | `AppLifecycle::Appeared` already sent at handshake; snapshots of the tree root and its reachable nodes (batched), `ChildrenChanged(app_root)` |
| Node added | snapshots for added subtree changed nodes; `ChildrenChanged(parent)`; `FocusChanged` if it is the focused node |
| Node removed (explicit or unreachable) | `NodeEvent::NodeRemoved { key }` per removed node (tombstone), `ChildrenChanged(parent)`; focus cleared or moved if it was the focused node |
| Role/state/label/description/value/attrs/bounds changed | `PropertiesChanged { node, mask }` with the exact `PropMask` bits (name/description/value/role/states/attrs/bounds/accessible_id); snapshot pushed |
| Focus changed | `FocusChanged { node }` (or `None` by clearing with a parent `ChildrenChanged`/no focus — see §5.1 for the app-level focus) |
| Children list changed | `ChildrenChanged { node }` + snapshots for newly reachable nodes; moved nodes reuse the same `NodeKey` (intern table), reordered parents get `ChildrenChanged` only |
| Text container text changed | `TextChanged { node, delta }` with a prefix/suffix scalar-offset delta **per container** (never a whole-document text diff); caret clamped by the core (ADR-0007) |
| Caret or selection changed | `CaretMoved { node: container, offset, origin: Unknown }` / `SelectionChanged { container }` |
| Live region with changed name/text | `Announcement { node, text }` (from `live` and label/text change), rate-limited by the existing notification path; no speech in connector |
| Bounds only | `PropertiesChanged { mask: BOUNDS }` + snapshot, no focus speech |

- Event coalescing and dedupe: the connector applies all frames available in one read batch to its
  tree, then emits **one** batch of snapshots (final state per node) and **one** coalesced event per
  `(node, kind)` per batch; intermediate states of a flooding producer never reach ingress. The
  ingress coalescer (ADR-0004) still handles core-side coalescing; `push` is O(1) and non-blocking
  (C-1). Focus events are never dropped (ADR-0001 §6.2); non-focus events collapse to the newest
  `PropertiesChanged`/`ChildrenChanged` mask.
- The connector never rewrites effective semantics; it emits `SrcRecord`s on snapshots
  (`NodeSem::rec`, `crates/gorca-model/src/node.rs`), and `FUSE` in the app actor computes
  `SemEntry` (FS-2, SM-8).

### 4.5 Transports and v1 framing

`TreeUpdateSource` is a transport seam: it yields `Session { identity: PeerIdentity, frames:
Stream<Frame>, sink: ActionSink }` and is implemented in 0.5 by:

1. **`ChannelSource` (in-process, tests and the testkit fake producer).** A tokio mpsc pair
   (`mpsc::Sender<Frame>`/`Receiver<Frame>`) plus a receiver for action frames; no sockets, no
   filesystem, no environment. Used by connector unit tests, conformance tests and core integration
   tests.
2. **`UnixSource` (local socket producer for tests and developer inspection).** The connector binds
   an `AF_UNIX` `SOCK_STREAM` listener at the configured path (default
   `$XDG_RUNTIME_DIR/gorca/accesskit.sock`, directory created 0700, socket chmod 0600; an existing
   non-socket path is refused, a stale socket of our own is replaced only after checking its type).
   A producer connects from the same uid; `SO_PEERCRED` yields its `(pid, uid)`; a foreign-uid peer
   is closed immediately and counted.
3. **Future Newton transport (not in 0.5).** A `gorca-connector-newton` (or a mode of this
   connector) implementing `TreeUpdateSource` over the Mutter `org.freedesktop.a11y.Manager` /
   `UpdateSink` protocol and the Wayland staging protocol; it feeds the same contract v1 types (via
   the AccessKit adapter) and the same normaliser. `ConnectorKind::Newton` remains reserved for it.

**v1 wire framing (UnixSource, JSON payloads, little-endian header):**

```
frame := magic[4]="GAK1" | version u16 (=1) | kind u8 | flags u8 | len u32 | payload[len]
kinds: 1 Hello, 2 Update, 10 Action, 11 Close
Hello  { protocol: 1, app_name?: string, toolkit?: string, producer?: string }
Update  <contract TreeUpdate as JSON; one tree update per frame>
Action  { tree: u64, node: u64, action: string, text?: string, range?: [u32,u32] }
Close   { reason?: string }
```

- JSON is chosen for v1 because `serde_json` is already used in non-neutral crates, test producers
  can be written in Rust or Python, and diagnostics are readable. The header carries a version so a
  binary encoding can be added as v2 without ambiguity. Limits: header/payload length checked before
  allocation; UTF-8 checked; unknown fields in payload rejected (strict decode, so a typo or wrong
  contract version is a protocol error, not silent garbage); unknown `kind` or version closes the
  session with a counted reason.
- **Handshake.** On connect the connector reads `Hello` (bounded 64 KiB, startup deadline 2 s). The
  producer may send `Hello` and `Update` frames in either order after connect; no `Update` is applied
  before `Hello`. `Hello` claims (app name, toolkit) are untrusted display/profile hints only. If no
  `Hello` arrives within the deadline or the first frame is invalid, the session closes.
- **Connection = app scope.** One producer connection is one application scope (like one AT-SPI bus
  name). A producer may send updates for several `TreeId`s (windows/surfaces); they are windows of
  the same app. The synthetic app root is created on first accepted tree.
- **Actions** go connector→producer as `Action` frames (fire-and-forget; no reply frame in v1,
  matching AccessKit's `DoAction` semantics). The connector replies to the core `ActionDone` as soon
  as the frame is written to the socket/buffer (or `NotSupported` if the node lacks the action);
  effect confirmation comes only from the next accepted update. A producer that never applies an
  action simply sends no update; the core sees no state change and does not invent one.
- **Close/EOF**: a closed socket retires the app (`AppLifecycle::Gone`), tombstones all nodes and
  removes the scope; a reconnect is a **new** app scope with a new `AppId` (unless identity dedupe
  reuses the session, which it does not: `AppId` serials are never reused).

### 4.6 Non-blocking, deadlines, backpressure and cancellation

- **Never block the connector or core.** Socket accept/read/write run on dedicated tokio tasks; frame
  decoding and tree application run off the accept loop in the session task (blocking JSON decode of
  a large frame may be moved to a blocking-safe worker with a size-based split; no `std::fs`/blocking
  read on a worker that serves requests). A slow/hung producer affects only its session: its
  requests are answered from its last applied tree or time out per C-2; the accept loop keeps
  accepting other producers.
- **Deadlines (C-2).** Every `BackendRequest` gets exactly one reply by `deadline + 5 ms`.
  Queries over the in-memory tree are local and synchronous (target p99 ≤ 0.2 ms; hard deadline
  unchanged); if the session is applying an update, it replies from the previous committed tree
  state and counts `stale_reads`, never waits for the producer. `Probe` answers `ActionDone` while
  the session is alive. A dead/closed session answers `Gone` (or `Timeout` if a request was queued
  past the deadline).
- **Busy throttle (C-3).** Core requests arrive on the bounded `AppPort.requests` (32 in flight);
  the session processes them in FIFO order and coalesces duplicate `Fetch` keys within a batch.
  There is no producer IPC in the query path, so `Busy` is not expected; if a queue cannot drain,
  reply `Busy` rather than dropping.
- **Snapshot backpressure.** `push_snapshot(batch)` goes to the bounded `AppControl` queue (64).
  On `PortError::Full` the session merges the pending nodes into a per-session dirty map (newest
  snapshot per node wins; bounded by `MAX_TREE_NODES` + byte budget) and retries on the next wake;
  when the queue stays full, it marks `resync_needed` and relies on the core's fill driver to
  `Fetch` on demand from the live tree (no data loss, only delayed cache fill). Snapshot batches are
  sized in chunks (e.g. ≤ 256 nodes / ≤ 512 KiB) so no single batch monopolises the app actor.
- **Event storms.** Contract frames are applied to the tree at wire rate only up to a per-session
  work budget per tick (e.g. 2 ms); remaining frames stay in the socket kernel buffer and are read
  in the next batch. A producer sending 10k updates/s coalesces into one final snapshot + one event
  batch per read cycle; ingress and app-actor costs stay bounded (existing coalescer, `R-3` dirty
  marks). Frames are never dropped silently: overflow closes the session with `Overflow` or sets
  `resync_needed`, counted.
- **Cancellation.** Connector shutdown cancels the accept loop, all session tasks, pending requests
  (`Gone`) and the listener; the socket file is unlinked on clean shutdown. A core app retirement
  closes `AppPort`; the session sees a closed port/control channel and stops applying and retires
  its tree (the AccessKit connector's own recovery path, §8.3).
- **Panic containment (C-6).** Each session is its own task; a caught panic (per-frame
  `catch_unwind`) drops that session and app scope only, counted `session_panics`; the connector
  task restarts unrelated sessions unaffected. No state is shared between sessions except counters.

## 5. Identity mapping (N-3)

### 5.1 App scope and process identity

- **One connection = one app scope.** The synthetic app root is a connector-owned node with
  `Role::Application` (LocalId reserved, e.g. `LocalId(0)` in this app) and children = live tree
  roots; `AppInfo.root` points to it. It is never a focus target; `CacheDump`/`Subtree` from it
  return the app's windows. When all trees close, the app is retired.
- **Verified process identity.** On UnixSource, `SO_PEERCRED` gives `(pid, uid, gid)`. The connector
  checks `uid == getuid()` and, through `gorca-identity`, reads `/proc/<pid>/stat` start ticks,
  confirms the pid still has that start time, and resolves `IdentityEvidence` via the identity
  helper/local `/proc` path (`verified_evidence`). Only then `ProcessIdentity { pid, start }` is
  set; otherwise `AppIdentity.process = None` (unverified) and `AppInfo.same_uid` reflects the uid
  check. For `ChannelSource` (in-process tests) the test harness supplies the `AppIdentity`
  explicitly; production code never uses `ChannelSource`.
- **`AppInfo` fields.** `app_name`/`toolkit` come from `Hello`/`TreeInfo` claims (untrusted; used for
  display, the `accesskit` source profile, extension matching and the privacy denylist), `pid` from
  the verified peer, `exe`/`evidence` from `gorca-identity`, `same_uid` from credentials,
  `connector_kind = ConnectorKind::AccessKit`, `web_engine` derived from the toolkit claim
  (`gecko`→`Gecko`, `blink`/`chromium`/`electron`→`Blink`, else `None`), `verified_shell = false`,
  `dump_complete = false` in 0.5 (conservative: a producer may omit hidden/offscreen nodes, so
  `CacheDump` is not assumed complete; full updates still push snapshots and the core fetches on
  demand), `sem_tables = Some(accesskit profile)`,
  `text_unit = Scalar`, `root = Some(app_root)`. `AppIdentity.caps = ConnectorCaps::empty()` in 0.5
  (no private-window detection).
- **Unverified apps.** Without a verified `ProcessIdentity`, the app can be owned only if
  `sources.prefer = "accesskit"` (§8.1); with the default `prefer = "atspi"` it is refused with
  `Refused { UnverifiedNonPreferred }` and counted (fail closed against double speech).
- **What is possible on Wayland without AT-SPI.** The kernel gives `SO_PEERCRED` pid/uid for a
  same-uid Unix socket; `/proc/<pid>/stat` (start time), `/proc/<pid>/exe` and `/proc/<pid>/cgroup`
  give the same verified identity evidence as the AT-SPI connector (`Exe`, `Snap`, `Flatpak`,
  `Desktop` when the interpreter is attested); the shared identity helper covers a sandboxed
  daemon. A Wayland **desktop id** (`*.desktop`) is not in `/proc`: it is self-reported in the
  environment (`XDG_*`, `BAMF_DESKTOP_FILE_HINT`) and is not trusted as identity; it may be added
  later only via a verified source (the portal or the compositor's app-id mapping). In a future
  Newton transport, the compositor knows the Wayland client pid (`wl_client_get_credentials`) and
  can supply `(pid)` plus surface/window geometry/focus; the June 2024 prototype passes **neither
  pid nor app id** (only surface ids), so those remain per-surface/unverified until the Newton
  transport adds it (N-4).
- **Surfaces and trees.** Each `TreeId` is a window/surface of the app. A `TreeUpdate` carries
  `focus: Option<NodeId>`; the connector tracks the last focus per tree and per app. When a tree
  reports focus, the app focus is that node; when the focused tree reports no focus or closes, the
  app sends no artificial focus (the core's `FocusSM` treats the app as having no focus; a
  `FocusChanged` is sent only for a concrete node). `WindowInfo.active` maps to the `ACTIVE` state
  on the tree root.

### 5.2 `NodeKey` and `LocalId`

- **N-3 scheme:** `LocalId` is assigned by an app-local interning table keyed by
  `(TreeId, NodeId)`, **not** packed shifts (`(tree_id << 32) | node_id` is rejected: it assumes
  32-bit ids and collides). A fresh pair gets a monotonically increasing local serial; **serials
  are never reused within the app**, so no generation field is needed. The table keeps the
  pair→serial entry until the key is tombstoned and evicted; if the same `(TreeId, NodeId)` is
  seen again after its node was removed, it is a new object and gets a **new** `LocalId`; no key
  is revived. `I-1` holds by construction; `I-3` (Gone never panics) follows from the tombstone
  map.
- **Tree replacement:** a full update with the same `TreeId` keeps keys for pairs that remain
  reachable and disappear-removes the rest; a new `TreeId` (or a `full` update with all-new nodes)
  assigns new keys. A node that changes parent/order keeps its key (same pair) and only its
  parent/children change; a full tree rebuild after a toolkit loss starts a new generation via new
  pairs (or a new `TreeId`) so stale keys never resolve to new objects.
- **Memory:** intern entries and tombstones are bounded by the mirror's node cap plus the session's
  tombstone cap; when a producer churns ids, old entries are evicted after the mirror tombstones
  them (a later re-add is a fresh key). This memory is accounted against the app's mirror budget.
- **App root** uses a reserved `LocalId(0)` that never appears in the intern table; tree node
  interned serials start at 1.

### 5.3 Text: container + scalar offset (N-3)

- **Text runs are never `NodeKey`s.** AccessKit/GTK text-run ids are unstable
  (`(layout_id << 32) | start_usv_offset`); contract v1 has no text-run nodes. The adapter (or test
  producer) flattens all descendant text runs of a text container in document order into the
  container's `TextData` (concatenating run text; inline objects become U+FFFC), computing scalar
  offsets and word starts. The container is the nearest node that owns text (e.g. a `TextInput`,
  paragraph/static-text container, or an editable node); its `LocalId` is stable across text edits
  because its `(TreeId, NodeId)` is stable.
- **Cursor/caret anchoring.** `TextQuery::CaretOffset` and `CaretMoved` offsets are Unicode scalar
  offsets into the container's `TextData.value` (TU-1). ADR-0007's text state stores
  `(container NodeKey, offset)`; if an earlier edit changes the text length, the offset is clamped
  to the new scalar length (T-3) and no spurious focus change is emitted. A text-run id changing
  never produces a node identity change, a `FocusChanged`, or a caret jump (verified by the N-3
  test: prepend text at the start of a paragraph, observe the container key stable and the caret
  offset unchanged/clamped).
- **Selections/caret** in `TextData` are optional; if absent, `CaretOffset` returns 0 and
  `Selections` empty, never an error unless the node has no text at all (`NotSupported`).
- **`AccessibleId`** maps the producer's author-provided DOM/HTML id (when present) to
  `SrcRecord::dom_id` (capped 256 bytes) and sets `PropMask::ACCESSIBLE_ID` on the snapshot only
  when the update carried the field; otherwise the bit is absent (never fabricated from node ids).
  For plugin `[[watch]] accessible-id` and document binding this is the same field the AT-SPI source
  uses; `gorca-sem-accesskit` never invents one.

### 5.4 N-3 verification

- Unit: interning/generation, tree replacement, re-add of a removed pair, no packed ids; text-run
  flattening (mixed scalar/astral text, inline U+FFFC placeholders); caret clamp; `accessible_id`
  presence/absence.
- Connector: a producer scripted to churn text-run-like children while keeping the paragraph id
  stable produces 0 `FocusChanged` and 0 `CaretMoved` to the wrong offset; a removed-and-readded
  node with the same `(tree,node)` gets a distinct `LocalId`.
- Core/private session: text editing and cursor movement on a fake AccessKit text node pass the
  same `TextState` tests as AT-SPI, with the container+offset invariant.

## 6. Mapping to the gorca model and semantic record

### 6.1 Capability flags

The connector declares what its transport/tree actually provides; the core reads the flags as data
and never infers capability from the connector name:

```rust
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AccessKitCaps {
    pub full_update: bool,      // full tree updates
    pub incremental: bool,      // incremental node updates
    pub bounds: bool,           // geometry in contract + WindowInfo
    pub actions: bool,          // action frames to the producer
    pub text: bool,             // container text; caret/selection optional
    pub value: bool,            // numeric/text values
    pub selection: bool,        // selection ranges
    pub live: bool,             // live-region announcements
    pub accessible_id: bool,    // author id when supplied
    pub private_window_detection: false, // X-10; false in 0.5
}
```

`AccessKitCaps` is reported in diagnostics (and by the testkit) and maps to `ConnectorCaps` for the
core policy (`PRIVATE_WINDOW_DETECTION` false). Capability flags never gate core invariants: an
operation the source lacks answers `BackendError::NotSupported` and the core's existing fallbacks
apply.

### 6.2 Role mapping (contract role name → `Role` + `SemRole`)

- **Complete table, explicit unmapped list.** `gorca-sem-accesskit` owns a table over every contract
  role name; unknown names map to `Role::Unknown`, `SemRole::Unknown` plus a raw attribute
  (`raw.accesskit_role` / `role_source = Engine`), and are counted. The test fails if a contract
  role (or an adapter-added role) is neither mapped nor on the documented unmapped list (M-10
  analogue, ADR-0022 §4: "AccessKit's ~180 roles need a mapping table with an unmapped list").
- Representative rows (exact AccessKit names are pinned by the adapter in §3.7; contract names are
  stable in v1):

| AccessKit/contract role | `Role` | `SemRole` | Notes |
|---|---|---|---|
| `button`, `default_button` | `Button` | `Button` | `Toggled` → `Press` (see states) |
| `toggle_button` | `ToggleButton` | `Button` | `Toggled` → `Press` |
| `check_box` | `CheckBox` | `Checkbox` | `Toggled` → `Check`; mixed → `Check::Mixed` |
| `radio_button` | `RadioButton` | `Radio` | `Toggled` → `Check` |
| `switch` | `Switch` | `Switch` | `Toggled` → `Check` |
| `text_input` | `TextEntry` | `TextBox` | editable text container |
| `multiline_text_input` | `TextEntry` | `TextBox` | `MULTILINE` state + `Ifaces::TEXT|EDITABLE_TEXT` |
| `search_input` | `TextEntry` | `SearchBox` | |
| `password_input` | `PasswordEntry` | `PasswordBox` | secret role (X-1); never log value |
| `spin_button` | `SpinButton` | `SpinButton` | numeric value range |
| `slider` | `Slider` | `Slider` | range |
| `progress_indicator` / `meter` | `ProgressBar` | `ProgressBar` / `Meter` | `Meter` only when role name says meter |
| `heading` | `Heading` | `Heading` | `props.level` → level group |
| `paragraph` | `Paragraph` | `Paragraph` | |
| `text_run` (never a node; flattened into container) | — | — | §5.3 |
| `link` | `Link` | `Link` | |
| `image`, `graphic` | `Image` | `Img` | |
| `list`, `list_box` | `List` | `List` / `Listbox` | |
| `list_item` | `ListItem` | `ListItem` | |
| `table`, `grid`, `tree_grid` | `Table` | `Table`/`Grid`/`TreeGrid` | |
| `row`, `cell`, `column_header`, `row_header` | `Row`/`Cell`/… | matching | |
| `menu`, `menu_bar`, `popup_menu` | `Menu`, `MenuBar`, `Menu` | matching | |
| `menu_item`, `menu_item_check_box`, `menu_item_radio` | `MenuItem`/`CheckBox`/`RadioButton` | matching | `Toggled` decides Check/Radio |
| `tab`, `tab_list`, `tab_panel` | `Tab`, `TabList`, `Panel` | `Tab`/`TabList`/`TabPanel` | |
| `tree`, `tree_item`, `outline` | `Tree`, `TreeItem` | `Tree`/`TreeItem` | |
| `toolbar`, `status`, `alert`, `tooltip`, `separator` | `Toolbar`, `StatusBar`, `Alert`, `Popover`?/`Label`, `Separator` | matching | alert/notification → `Alert` |
| `dialog`, `alert_dialog` | `Dialog` | `Dialog` / `AlertDialog` | modal → `StateSet::MODAL`; `alert_dialog` uses `SemRole::AlertDialog` |
| `window`, `frame` | `Window` | `Window` | tree root window |
| `application` | `Application` | `Application` | synthetic app root only |
| `document`, `web_document`, `iframe` | `Document`/`DocumentWeb` | matching | `WebDocument`/`Html`→`DocumentWeb` |
| `landmark` / region names | `Landmark` | `Region`/`Main`/… by role name | |
| `label`, `static_text` | `Label`/`StaticText` | `StaticText` | |
| `terminal` | `Terminal` | `Terminal` | if a toolkit exposes it |
| unmapped/unknown | `Unknown` (+ raw attr) | `Unknown` | listed, counted |

The table is **data + tests**, not scattered matches: `gorca-sem-accesskit` exposes
`role_of(raw) -> (Role, SemRole, RoleSource, Notes)` and the golden test enumerates every role in
contract v1 (and the adapter's translation table once upstream AccessKit is added). AT-SPI quirk
rows do not apply to this family; the `accesskit` source-profile bundle has no AT-SPI rewrites and
PI `["p0"]`.

### 6.3 States, properties and `SrcRecord`

- Contract state bits map one-to-one into `StateSet` where a core bit exists: `FOCUSED`→FOCUSED,
  `FOCUSABLE`→FOCUSABLE, `DISABLED`→DISABLED (and `ENABLED` clear), `HIDDEN`→clear SHOWING and
  VISIBLE (otherwise SHOWING|VISIBLE set if the source carries bounds/visibility), `SELECTED`→
  SELECTED, `EXPANDED`→EXPANDED, `COLLAPSED`→COLLAPSED, `READ_ONLY`→READ_ONLY, `REQUIRED`→REQUIRED,
  `INVALID`→INVALID, `BUSY`→BUSY, `MODAL`→MODAL, `MULTILINE`→MULTILINE, `HAS_POPUP`→HAS_POPUP,
  `ACTIVE`→ACTIVE, `VISITED`→VISITED, `SELECTABLE` derived for option/tab/list-item roles where the
  source has a selection model, `TRANSIENT`/`MANAGES_DESCENDANTS` only when the contract says so.
- **`Toggled` is role-dependent** (ADR-0022 §4): on `check_box`/`switch`/`radio_button`/
  `menu_item_check_box`/`menu_item_radio` it fills the `check` group (`Check::Off|On|Mixed`);
  on `button`/`toggle_button`/`menu_item` it fills the `press` group (`Press::Off|On`). `Mixed` sets
  `StateSet::MIXED`. The three-valued contract property avoids treating "not carried" as off.
- **Attributes → `SrcRecord` groups** (`known` mask set for every group the node record carries):
  role → `role`; label → `name` (plus `NameFrom` derived from role: content roles such as button,
  link, list item, row, cell, tab, tree item get `NameFrom::Content` when `label` is empty; the
  connector does not compute accname consumer-side beyond the source's label, so an empty label
  stays empty and `FUSE` S3 name-from-content may fill it; ADR-0022 §4); description → `description`;
  states → `check`, `press`, `expand`, `select`, `invalid`, `avail`, `flags` (read-only, required,
  busy, multiline, modal, etc.); `props` → `current`, `popup`, `level`, `setpos`, `grid`, `live`,
  `orientation`, `sort`; `role_description` → `role` text; `prop.name_from` if the adapter supplies
  it overrides the derived `NameFrom`; `dom_id` = `accessible_id`; `raw_role` = contract role hash
  for logs; `notes` = UNMAPPED_ENGINE_ROLE / INVALID_* / TRUNCATED / MALFORMED_NUMBER analogues.
  The exact `SrcRecord` is covered by golden fixtures (one per role/state/property family) and the
  same `gorca-fuse` acceptance tests as the AT-SPI normaliser (F1–F19 subset, §7.3).
- **Unknown vs Absent (A6).** A node record is complete, so a missing optional property is
  `Absent`/default only where the source's semantics say so; the connector limits `known` to groups
  the source carries (e.g. an `accesskit` tree with no `live` property does not claim `live`
  known). States are carried on every node record, so `STATES` is known for every snapshot; text is
  not in `SemEntry` (it goes through `TextQuery`, ADR-0007).

### 6.4 Values, bounds and geometry

- **Values.** `ValueData::Range` → `Value::Range { current, min, max }` when finite and
  `min <= max` (otherwise `Value` absent + counted `bad_value`); `ValueData::Text` → `Value::Text`
  capped at 1 KiB (same cap as ADR-0024 page strings); password values are carried for the core's
  secret path (PR-0: password text is spoken through the existing echo/secret rules) but never
  logged (PR-3/`redact`). `value` is part of the snapshot's `VALUE` mask and `SrcRecord`'s raw fields
  where the semantic model carries them.
- **Bounds coordinate space.** Contract bounds are **physical pixels relative to the tree root**
  (window/surface local). The connector converts to logical pixels with `scale` (default 1.0) and
  stores `Rect { x, y, w, h }` in the node snapshot in **window-local logical pixels**, the same
  space as `PointTarget::Window`/`ToplevelHint` and GTK4 `WINDOW` coordinates (ADR-0025 §2.4;
  GTK4 SCREEN returns 0,0, so window-local is the usable space). `WindowInfo.origin/size` are global
  logical coordinates used only for `ToplevelHint` (`atspi_origin`, `atspi_size`) and diagnostics.
  Negative/NaN/absurd bounds are Absent (V-6), never clamped to a fake rectangle. The core keeps
  its existing rule that `PRESENT` does not require `BOUNDS`; focus speech does not fetch geometry.
- **HitTest** takes `point` in the coordinate space of `root` (the tree root's window-local
  logical space when `root` is in a tree). The connector answers the deepest showing node whose
  bounds contain the point, considering paint order (later siblings above earlier), bounded by the
  node count; a point outside all bounds returns `Hit(None)`. If the tree has no bounds capability
  (`AccessKitCaps.bounds = false`), `HitTest` answers `Hit(None)` (not an error) and `Locate`
  answers `NotSupported`.
- **Locate (ADR-0025).** With bounds available, `Locate { node, offset, strict, aim }` computes the
  visible rectangle from the node bounds clipped by its ancestors' bounds within the tree root (and
  the tree's window rect), picks the point per `LocateAim` (centre, 1/1000 `At`, or `Outside` strip
  for the excluded descendant), and returns
  `PointTarget::Window { top: ToplevelHint { pid, title, atspi_origin: origin, atspi_size: size,
  child_space: ChildSpace::Toplevel, pid_is_proxy: false, active: window.active }, x, y }` where
  `x,y` are window-local logical. `offset` uses the container's `lines` geometry when provided;
  without it, `offset` Locate returns `NotSupported`. `strict = true` requires an application hit
  test that contract v1 lacks (`hit_test` capability false in 0.5): the connector refuses
  conservatively with `BackendError::Protocol(LOCATE_COVERED)` (never a click on an unverified
  surface), while non-strict Locate returns the geometric point. A future Newton transport may add
  a verified hit test and lift this refusal.

### 6.5 Text queries

- Supported locally from `TextData`: `GetText { range }` (scalar offsets, clamped to scalar length,
  reply capped at 64 KiB), `CaretOffset`, `Window { around, radius }`, `AtOffset { unit }`
  (char/word/line/paragraph using `word_starts`/lines; sentence falls back to `NotSupported`),
  `Selections`, `Screen` (whole text + caret, keeping the end if over the reply cap).
- `VisibleLines` is answered from `TextData.lines` when the contract supplies line rectangles;
  otherwise `NotSupported` (core falls back to flat text/review rules). `Format` is
  `NotSupported` in v1 (no formatting attributes in the contract), unless a future adapter adds
  them. Offsets in replies are Unicode scalar offsets (TU-1); no UTF-16 conversion in the core.
- Text is clamped and bounded (T-3: never send negative offsets; reply caps 64 KiB; a hostile
  producer cannot make gorca copy megabytes). `TextChanged` deltas are computed per container from
  prefix/suffix comparison of scalar sequences, bounded by the changed range, never O(document).

### 6.6 Actions, Collection, CacheDump, Probe, and connector obligations

- **Action mapping** (`ActionReq` → contract action frame):
  `DoDefault`/`Click` → `click` (if actions list has it; `NotSupported` otherwise); `Focus` →
  `focus`; `SetCaret { offset }` → `set_text_selection` with collapsed range `[offset, offset]`;
  `Select` → `set_text_selection`/`select` by role; `ScrollTo` → `scroll_into_view`; `ContextMenu` →
  `show_context_menu`; `SetValue { value }` → `set_value` with text or number. `ActionDone` is
  returned when the frame is accepted by the transport buffer; if the connection is gone,
  `BackendError::Gone`. No action is ever retried silently by the connector; the core's own action
  policy (ADR-0028/ADR-0032) owns retries/confirmations.
- **Collection** matches role/state predicates locally over the tree (`max_results` honored,
  bounded scan ≤ tree node cap), returned as `Matches`. `CacheDump` returns all reachable nodes as
  snapshots in bounded `SnapshotBatch` chunks (`truncated` true if the node cap was hit); a full
  tree is a valid dump. `Probe` answers `ActionDone` immediately when the session is alive.
- **C-1..C-6.** `push` ≤ 1 µs p99 (ingress push), every request answered or dropped by
  `deadline + 5 ms`, `Busy` throttling via the bounded request queue, raw roles/states mapped by
  tables with `Role::Unknown` + raw attr, C-5 ownership enforced by the core registry, C-6
  malformed input contained per session (V-10/V-12). No blocking call on a tokio worker: socket
  I/O is async; any blocking `/proc` read is offloaded as in the AT-SPI connector.
- **Source profile.** `AppInfo.sem_tables` is the `accesskit` bundle from `gorca-sem-accesskit`
  (validated by `gorca-fuse::QuirkSet::parse`/`parse_pi`/`parse_inexpressible` in tests). The
  profile selector is data; initial rows classify by toolkit claim (`gecko`, `blink`,
  `gtk4`/`gtk` if the adapter reports it, else `default`), all with no AT-SPI-specific rows.

## 7. ADR-0024 fact-source conformance

### 7.1 AccessKit is a Primary source

Per ADR-0024 §2.1 a Primary source owns existence, mints `NodeKey`s, uses an in-band transport
(ADR-0004 ingress + snapshots), and has default tier T1 platform. It is **not** a `FactSource`:
`FactEngine::ensure_source` rejects `SourceClass::Primary`
(`crates/gorca-core/src/fact_runtime.rs:781-791`). It produces `SrcRecord`s through one normaliser
(`gorca-sem-accesskit::normalise`, SM-4) and `FUSE` in the app actor turns them into `SemEntry`
(FS-2). It never implements `FactPort`, never writes effective semantics, and its facts are scoped
to its own app (`AppId`/`NodeKey`), which is pinned by the connection (FS-11 analogue).

| ADR-0024 invariant | How the AccessKit primary satisfies it |
|---|---|
| FS-1 core imports no source type | `gorca-core` has no dependency on `gorca-connector-accesskit` or `gorca-sem-accesskit` (xtask rule 3/14 + test) |
| FS-2 only FUSE writes effective semantics | connector emits `NodeSnapshot` + `SrcRecord`; app actor `FuseWriter` runs `FUSE` |
| FS-3 real-node existence is primary-only | connector owns tree node existence; non-primary sources never create real nodes |
| FS-5 freshness/binding | primary values are fresh at update seq; non-primary anchors/bindings unchanged; no binds in 0.5 |
| FS-6 non-primary never awaited on key→speech | connector is primary; its pushes are O(1); no producer IPC in presentation |
| FS-8 privacy exclusions | §9: X-1/X-5/X-6/X-10/X-11 fail-closed; browser web apps refused when private-window detection is absent |
| FS-11 scope pinned by transport | connection = app scope; `AppId` cannot be chosen by the producer; no cross-app facts |
| FS-12 taint | primary output is untainted; any future secondary facts remain tainted by ADR-0024 |

### 7.2 Explain and source directory

- `wire_sources.rs` seeds `ATSPI_SOURCE` (slot 0, generation 0) as today and, when
  `sources.accesskit = true`, registers `ACCESSKIT_SOURCE = SourceId { slot: 1, generation: 0 }`,
  name `"accesskit"`, class `Primary`, tier `T1Platform` (`crates/gorca-core/src/commands/diag.rs`
  and `crates/gorca-daemon/src/wire_sources.rs`). Non-primary runtime slots start at `0x8000`, so
  slot 1 never collides.
- `explain` currently labels the observed primary with `sources.label(ATSPI_SOURCE)`
  (`diag.rs:398`). ADR-0014 changes the explain call to receive the owning app's connector kind
  (already known by the Reader/app handle from `AppInfo`) and label `Atspi` → `atspi`,
  `AccessKit` → `accesskit`; an entry with no app context keeps `atspi`. The `SourceDirectory`
  entries are still the process list; the per-app label is what names the primary facts.
- Diagnostics counters include per-source app counts, updates applied/dropped/invalid, nodes,
  actions sent, `stale_reads`, `session_panics`, dedupe outcomes (§8.6). They are redacted (no
  text) and surfaced in `gorca ctl status`, the diagnostics bundle and the presentation log only as
  counters/labels.

### 7.3 Conformance kit reuse

- **Connector conformance** (`gorca-testkit::conformance`): run C-1 push cost, C-2 deadline
  (requests through `ChannelSource` and UnixSource), C-3 busy, C-4 table mapping, C-5 scope
  ownership, C-6 malformed input against `gorca-connector-accesskit` in unit tests (generous debug
  bounds) and in the 0.5d perf run (tight release bounds).
- **Primary semantic conformance**: `gorca-sem-accesskit`'s golden fixtures replay through
  `gorca-fuse` in unit tests for the applicable F1–F19 properties (scope/role/absent/derived/
  unknown/source-profile) and through the app actor integration tests. The pure fact conformance
  kit (`gorca-testkit::fact_conformance`) remains for non-primary sources; AccessKit does not use
  it, and no `FactSource` trait implementation is added for it.
- **Mapping coverage**: every contract role/state/property/action is exercised; unmapped list
  asserted; unknown raw role maps to `Role::Unknown` with raw attr.

## 8. Side-by-side with AT-SPI: N-4 dedupe and the fused model

### 8.1 Policy

ADR-0022 A8: "per-app connector dedupe (the native tree wins: Newton for Newton apps, AT-SPI
otherwise). Node-level fusion only on exact keys; structural matching is diagnostics only."
ADR-0001 C-5: one owner per app scope. ADR-0014 implements the first sentence deterministically and
defers the second:

- **Identity key.** `ProcessIdentity { pid, start }`, verified same-uid (`SO_PEERCRED` + shared
  `gorca-identity`). Two announcements with equal `ProcessIdentity` are the same application.
  Unverified announcements have no key and can never be matched by identity.
- **Preference.** `sources.prefer = "atspi"` (default) or `"accesskit"`, fixed for the process
  lifetime (restart to change). The preferred connector is the **owner** for an identified app,
  regardless of which connector announces first; the other source is refused with
  `RegistrarError::Deduplicated { preferred }` and keeps retrying with bounded backoff (same
  pattern as AT-SPI's `announce_failed` backoff; no permanent refusal).
- **Unidentified app** (no verified `ProcessIdentity`): only the preferred source may own it while
  both connectors are enabled. With default `prefer = "atspi"`, an unidentified AccessKit app is
  refused (`Refused { UnverifiedNonPreferred }`) and counted; with `prefer = "accesskit"`, an
  unidentified AT-SPI app would be refused while AccessKit is enabled — documented cost of opting
  into AccessKit as the preferred source (browsers still remain on AT-SPI by the X-10 guard, §9.5).
- **AT-SPI is always enabled** in 0.5 (no `sources.atspi` off switch): it is the baseline reader;
  `[sources]` only adds AccessKit and picks the preference.

### 8.2 Core arbitration (C-5b)

`ScopeRegistry` (neutral, `gorca-connector-api`) gains an identity index and preference:

```rust
pub struct ScopeRegistry { /* scopes, next_serial, budget */ preference: SourcePreference,
                           owners: HashMap<ProcessIdentity, AppId>,
                           apps: HashMap<AppId, OwnerMeta> }
```

`register(connector, scope, &info, &identity, cfg)` returns `RegisterOutcome::Registered {
channel, preempted }` or an error. State table (per `ProcessIdentity`; unverified keys are unique
per scope and follow the preferred-only rule):

| State \ Event | Announce by preferred connector | Announce by non-preferred connector | Owner retires (`Retire` / app gone) | Announce with unverified identity |
|---|---|---|---|---|
| **Unclaimed** | → **Owned** (accept; preempt nothing) | → **Owned** (accept; lower may own until a preferred challenger arrives) | — | preferred: accept (unique unverified scope); non-preferred: `Refused(UnverifiedNonPreferred)` |
| **Owned by preferred** | same scope → `Duplicate` (C-5); another scope of the same identity → `Deduplicated { preferred }` | → `Deduplicated { preferred }` (no app actor) | → **Unclaimed**; refused connector retries and succeeds | as above |
| **Owned by non-preferred** | → **Owned by preferred**; old owner retired (`preempted = [old AppId]`), new app actor starts | same scope → `Duplicate`; another scope of same identity → `Deduplicated { preferred: owner }` | → **Unclaimed** | as above |

- **Order-independent:** for the same pair of announcements the final owner is always the preferred
  connector's app; the loser never gets a second app actor, and preemption only occurs once.
- **Preemption mechanics.** The registrar service in `gorca-core` (`runtime.rs:840-885`) handles the
  returned `preempted` list by retiring each preempted app exactly like `Retire` (remove from
  `ScopeRegistry`, cancel actor token, remove mirror/app entries, send `AppGone` to the Reader) and
  then spawning the new actor; the old connector's `AppPort` is closed. The AccessKit session sees
  a closed port/control channel and retires its local app (keeps the tree in memory for a bounded
  retry window; retries announce with backoff while the session lives). The AT-SPI connector's
  closed ingress is noticed by the drain (`IngressSender::is_closed`) and the router re-announces
  on the next event (`events/router.rs:836-864`); when AT-SPI is preempted by `prefer=accesskit`,
  its next announce gets `Deduplicated` and backs off, so no double actor exists.
- **Retire/re-announce race:** if the preferred app retires, the non-preferred connector's retry
  succeeds and becomes owner; no keyed entry is left behind (entries are removed on retire or by
  app teardown).
- **No view merging:** C-5 stays; the registrar never merges two connectors' views of one app
  (ADR-0001 §5.1). The preemption replaces the owner at the app-actor granularity.

### 8.3 No double speech and the fused model

- **One node, one primary.** With one owner per app, every node has exactly one `AppId`/`NodeKey`
  and one app actor; `FUSE` runs with `Profile::new(&[PrimarySlot::P0])`
  (`crates/gorca-core/src/app_actor/fuse.rs:380-391`) and the `accesskit` profile's PI is `["p0"]`.
  No utterance can be produced twice for the same app, because the second connector has no port and
  no mirror. The AccessKit primary is registered in the explain directory as `accesskit` (slot 1 of
  `SourceDirectory`, not a FUSE `PrimarySlot`); `PrimarySlot::P1` remains reserved and unused.
- **Node-level fusion deferred.** ADR-0022 A8's "node-level fusion only on exact keys (AccessKit
  node id in the AT-SPI object path)" is **not implemented in 0.5**: it requires two `AppPort`s on
  one app actor, `Exact`-key binding for AccessKit ids into AT-SPI paths (the AT-SPI adapter's
  object_id mapping), and per-group `PI` rows with two primaries. The two-slot register layout
  already supports it (`MAX_PRIMARIES = 2`, `PrimarySlot::P1`), and `AnchorKey::Exact` has a key
  space namespace (`crates/gorca-model/src/fact.rs:33-65`); a later ADR can attach a second
  primary to an existing app when a real Newton/AT-SPI bridge exists. Until then, a dual-exposed
  app is owned by exactly one connector and its app actor has one primary view.
- **Per-application / per-role selection.** Application-level selection is the identity-keyed
  arbitration above (including verified identity and preference); there is no per-role connector
  switching in 0.5. Inside one app, `PI`/role tables select how the owning connector's values map
  into groups; role mapping is §6.2. Per-app preference overrides via profiles (ADR-0016 PS-5) are
  future work; the global `prefer` key is the 0.5 control.
- **Relationship to DocSource attachments.** A future browser `DocSource` (CDP/WebExtension) may
  attach to an AT-SPI document (C-5a, ADR-0003) and never owns the app; AccessKit in 0.5 has no
  doc source and owns no browser apps (§9.5). This preserves C-5a unchanged.

### 8.4 Diagnostics, counters and explain for dedupe

- Counters: `sources_announced{connector}`, `sources_deduped{connector}`, `sources_preempted`,
  `sources_unverified_refused`, `sources_web_refused`, `sources_retries`, per-session
  `updates_applied`, `updates_invalid`, `updates_dropped_stale`, `nodes_live`, `snapshots_pushed`,
  `actions_sent`, `stale_reads`, `session_panics`, `protocol_errors`, `bytes_in`; dedupe decisions
  log only connector kind + redacted app label (`AppId`, pid/start hash or length) at debug, never
  content.
- `explain` names the owning primary (`accesskit` or `atspi`) per app; a dedupe refusal is visible
  in diagnostics as `deduped_by=atspi` and in the `gorca ctl status` counters. The presentation log
  records connector kind in its app meta (already present via `AppInfo.connector_kind`).
- Metrics below (§12) verify N2 (no double speech) and the latency non-regression when both
  connectors are loaded.

## 9. Privacy and secret handling (fail-closed)

### 9.1 Principles

- PR-0 unchanged: speech, braille and navigation output are never filtered; secret marks govern
  perception, find, copy, logs, history, plugins and diagnostics. The AccessKit connector must not
  create a side channel around X-1..X-11: it feeds the same core secret path and never writes text
  into its own logs, traces or counters.
- TP-1/TP-3 analogue: the only transport in 0.5 is a same-uid `AF_UNIX` socket (or the in-process
  test channel); no network, no D-Bus, no key input, no screen capture. Logs carry at most a 4-byte
  key prefix or lengths/counts (PR-3). Diagnostics never include labels, values or text of secret
  nodes; `explain` uses the existing redaction (`doc/diag` secret rules).
- The connector treats every producer byte as untrusted (C-6); tree validation, string caps and
  session isolation are the first line of defence; the core's secret pipeline is the second.

### 9.2 X-1 password roles and log redaction

- Contract role `password_input` maps to `Role::PasswordEntry` and `SemRole::PasswordBox`; the
  fused entry's `SemFlags::SECRET`/role signal drives `is_secret_node`/`entry_is_secret`
  (`crates/gorca-model/src/redact.rs:18-45`). Password text is carried in snapshots/`TextData` so
  the core's editing/echo/secret pipeline can use it (password text is spoken by the reader but
  never logged — `redact.rs` module doc); connector debug logs and diagnostics never print
  `label`, `value`, `text`, `description` or `accessible_id` for any node, and never print any
  string from a sensitive app. `Text`/`Value` traces in tests use the same redaction helper.
- `password_input` children: the value/text stays on the password node/container; error strings
  and validation messages are separate nodes and follow normal rules. The connector does not
  inspect or log secret content while validating updates.

### 9.3 X-5 sensitive applications

- `AppInfo` for an AccessKit app populates `app_name` and `toolkit` from the Hello/claims (matched
  conservatively by `SensitiveMatcher`), `exe`/`evidence` from verified `gorca-identity` (`/proc`
  executable name, snap/flatpak/desktop evidence), `pid`, `same_uid`. The shared app-actor path
  (`app_actor.rs:197-205,409-470`, `app_is_sensitive`) applies the X-5 denylist as for AT-SPI and
  latches the app secret sticky for its lifetime; find, copy, speech history, logs and plugins
  omit its text as everywhere else. A provisional/placeholder `AppInfo` (empty/unknown toolkit or
  empty name, `app_actor::info_is_placeholder`) stays secret until resolved; the connector sends
  `Appeared` once with complete claims (or the app stays placeholder-secret, fail-closed).
- Because claims are untrusted, a spoofed `app_name` cannot make a sensitive app *less* secret: the
  matcher is tested against all of name, toolkit and verified exe; hiding a sensitive identity by
  lying is the same-user threat model already documented for plugins (ADR-0026 §2.7) and does not
  weaken the core (the connector never grants capabilities).

### 9.4 X-6 modal dialogs and password subtrees

- Contract `MODAL` state and `dialog`/`alert_dialog` roles map to `StateSet::MODAL` and dialog
  semantics, so the core's X-6 detector sees the same structural shape as AT-SPI: a modal
  `Dialog`/`AlertDialog` holding a password node marks the whole subtree secret. Window-nested
  dialog shapes apply; `verified_shell = false` (AccessKit cannot verify the Shell in 0.5), so the
  Shell-specific exception is not used. Missing `MODAL` state on a dialog is not invented; the
  source carries what it has, and a dialog without the state relies on the password node itself
  (X-1) — same as AT-SPI.

### 9.5 X-10 private/incognito windows and browser apps

- AccessKit 0.25 / Newton has no private-window flag, and 0.5 implements no AccessKit-native X-10
  detector. `AccessKitCaps.private_window_detection = false` and `ConnectorCaps` leaves
  `PRIVATE_WINDOW_DETECTION` clear. The **core fails closed**, neutrally: an app whose
  `AppInfo.web_engine != WebEngine::None` may be owned only by a connector declaring
  `PRIVATE_WINDOW_DETECTION` (the AT-SPI connector declares it, because its attached web document
  source implements X-10). An AccessKit app with a claimed gecko/blink toolkit is refused with
  `Refused { WebAppWithoutPrivateDetection }` and counted; it never becomes a second, undetected
  browser surface. Trusted native/non-web AccessKit apps (the 0.5 test scope) are unaffected.
- A future Newton transport can add a verified private-window signal from the compositor and
  declare the capability; until then X-10 cannot be bypassed through AccessKit.
- A private window is never inferred from a title or a name in the core; the rule is structural
  and capability-based, not app-name-based.

### 9.6 X-11 obvious secrets, announcements, and PR-0

- X-11 is applied at the shared perception/embedding sinks (ADR-0002), not in the connector;
  AccessKit text flows through the same sinks when perception is later enabled. The connector
  emits live-region `Announcement` events only through the core's existing notification path
  (which applies secret checks and rate limits); it does not speak and does not put text into
  counters. PR-0 output (speech/braille/navigation) is never filtered by this connector.

### 9.7 Socket and process trust model

- The UnixSource listener is created only when `sources.accesskit = true`, in a 0700 directory as a
  0600 socket owned by the user; a pre-existing path that is not a socket of this user is refused
  (no deletion of arbitrary files). Peer credentials are checked with `SO_PEERCRED`: `uid` must
  equal the daemon's effective uid; a different uid is closed and counted without reading its
  frames. `ProcessIdentity` requires a verified same-uid `(pid, start)`; identity helper failures
  fail closed (unverified, no dedupe, policy refusal under default preference).
- No key events, no grabs, no `org.a11y.Status` writes, no D-Bus, no environment reads in the
  connector (rule 8: daemon `main` resolves the socket path and passes it in options). The
  connector never touches the live session except through the core's normal app pipeline; tests
  use private sessions and temp runtime dirs.
- Same-user adversary caveat: a same-uid process can connect and present an arbitrary tree (it
  could already do so over AT-SPI). AccessKit ownership grants it nothing beyond what the core
  already gives any untrusted app tree; it cannot mint another app's `AppId`, cannot own a matched
  AT-SPI app under default preference, and cannot bypass the X-5/X-6/X-10 rules above.

## 10. Configuration: `[sources]` and schema 9

### 10.1 Keys and schema bump

Schema 8 (`crates/gorca-config/src/settings.rs:10`) has no `[sources]` section; unknown sections are
diagnosed. The new source needs three process-wide keys, so this ADR **bumps the schema to 9**
(one migration, serialized by CF-8; ADR-0005 §7 allows one bump per feature). Migration 8→9 is
stamp-only (comments and unknown keys preserved), like migrations 1→2..7→8
(`crates/gorca-config/src/load.rs:75-86`). Schema 9 fits one bump for all three keys (CF-8).

| Key | Default | Allowed values | Meaning |
|---|---|---|---|
| `sources.accesskit` | `false` | `true`, `false` | Enable the AccessKit-tree connector (AF_UNIX listener at `accesskit_socket`). Off: no task, no socket, no threads, no cost. |
| `sources.accesskit_socket` | `""` | string | Absolute path of the producer listener; empty means `$XDG_RUNTIME_DIR/gorca/accesskit.sock` (resolved in the daemon; ≤ 107 bytes, no NUL). The directory is created 0700 and the socket 0600; a non-socket path is refused. |
| `sources.prefer` | `"atspi"` | `"atspi"`, `"accesskit"` | Cross-connector owner preference (N-4) for verified same-process apps and the only source allowed to own unidentified apps while both connectors are enabled (§8.1). |

- **Scope/apply:** all three are `KeyScope::Base`, `vendor = false`, `privacy = true`, `Apply::Restart`
  (`row_restart`, `row_since(..., 9)`); add the `classify` branch for section `sources` returning
  `(Base, false, true)`. This matches ADR-0016 §2.3 ("`sources.*` … privacy, never vendor-set",
  PE-1b global edits), with Base (not App/Doc) because connector lifecycle and cross-source
  ownership are process-wide in 0.5; the future per-scope `sources.browser_bus`/`perception.*`
  opt-ins remain App/Doc per PS-5.
- **Hot reload vs restart:** `[sources]` is read once at startup (like `[plugins] enabled`,
  `docs/config-reference.md:226-237`); `gorca ctl set sources.*` saves to L5 and reports a restart
  required; the config task does not start/stop the connector live. Rationale: the arbitration
  table/preference and listener lifecycle are fixed for the process lifetime; live re-arbitration
  would churn app actors and requires a separate epoch design (future ADR if needed). Disabled
  paths perform no socket bind, no task spawn and no polling.
- **Validation:** `sources.accesskit_socket` empty or absolute, length ≤ 107, parent creatable;
  `sources.prefer` one of the two enum names; unknown keys get the existing `did_you_mean`
  diagnostic; defaults print under `## Default configuration` in `docs/config-reference.md` with
  `schema = 9`; `gorca config check` reports invalid values; schema 8→9 migration fixture in
  `crates/gorca-config/tests/fixtures/`.
- **No keymap, commands or speech keys.** No new default bindings or `CoreCmd`; no new
  `report.*` keys because the feature produces no automatic announcement (developer feature;
  the owner's "every new announcement gets a report key" rule applies only when one is added —
  Q-4 notes one optional diagnostic notice). Explain labels (`accesskit`) and `gorca ctl status`
  counters are diagnostics, not speech; no new catalog strings are required (if a notice is later
  added, it gets a catalog id and a `report.sources` key in the same change).

### 10.2 Daemon wiring and supervision

- The daemon reads `settings.sources` at startup (after config load and before `Core::run`),
  computes the effective socket path from `XDG_RUNTIME_DIR` in `main`/daemon (rule 8; the
  connector takes `AccessKitOptions { socket: Option<PathBuf>, ... }` and never reads env), and
  sets `CoreConfig.source_preference` from `prefer`.
- When `sources.accesskit = true`, the daemon spawns a supervised task (same pattern as
  `supervise_connector` for AT-SPI, `crates/gorca-daemon/src/lib.rs:368-397`) with
  `ConnectorId(2)` (or the next free id; AT-SPI keeps id 1) and `ConnectorKind::AccessKit`; on
  connector failure it restarts with backoff. It seeds `ACCESSKIT_SOURCE` in the `SourceDirectory`
  at startup when enabled. When disabled, no task and no source entry exist; the AccessKit tests
  that run the connector directly use their own `ConnectorId`.
- Shutdown cancels the connector task, closes the listener, unlinks the socket file and closes
  live sessions (all apps Gone). Safe mode (`--safe-mode` / `[plugins]` analog): AccessKit is off
  in safe mode regardless of the key? **Yes** for 0.5: safe mode starts no AccessKit listener
  (developer source, no user value in safe mode) and logs one info line; Q-5 records this.

## 11. Invariants and failure modes

### 11.1 Invariants

- **A14-1** The core has no type, import or transitive dependency on `accesskit*`,
  `gorca-connector-accesskit` or `gorca-sem-accesskit` (xtask rule 1/3/14 + test).
- **A14-2** One connector owns an app scope; the same `ProcessIdentity` has at most one owner; the
  preferred connector always wins regardless of announcement order (C-5, C-5b).
- **A14-3** Every applied node has exactly one `NodeKey` per `(TreeId, NodeId)` lifetime; keys are
  never reused for a different object (I-1); resolving a removed key yields `Gone` (I-3).
- **A14-4** Text runs are never node keys; every caret/selection is anchored to a text container
  node + scalar offset (N-3); cursor movement never depends on a run id.
- **A14-5** A malformed update or frame never panics, never affects another session/app, and is
  counted; 3 consecutive invalid frames close the session (C-6, V-10).
- **A14-6** Every request is answered (or its reply dropped) by `deadline + 5 ms`; no producer IPC
  is on the query path; `push` ≤ 1 µs p99 (C-1/C-2).
- **A14-7** Non-focus events and snapshots coalesce per read batch; focus events are never
  dropped; snapshots are chunked and retried; no unbounded per-app queue.
- **A14-8** AccessKit output is `SrcRecord` only; effective semantics are produced by `FUSE` in the
  owning app actor (FS-2); no secondary/mixed-source value enters a primary group.
- **A14-9** X-1/X-5/X-6/X-10/X-11 fail closed: password roles/states are mapped, sensitive app
  matches are evaluated on all identity fields, browser apps are refused without
  `PRIVATE_WINDOW_DETECTION`, and no text reaches connector logs/diagnostics.
- **A14-10** `[sources]` defaults off; disabled means no socket, no task, no threads, no cost; all
  three keys are Base privacy restart keys; schema 9 migration is comment-preserving.
- **A14-11** `gorca-identity` is the single implementation of `/proc` verification and the identity
  helper; both connectors report the same `(pid, start)` for the same process.
- **A14-12** Newton runtime remains out of scope (R5): no Newton D-Bus/Wayland code, no key
  events, no broadcast keyboard channel in 0.5.

### 11.2 Failure modes

| Failure | Behaviour | Recovery / counter |
|---|---|---|
| Malformed/invalid frame or update | Drop frame; mark tree `needs_resync`; 3 consecutive → close session | `updates_invalid`; next full update resyncs; session close retires app |
| Oversize frame/tree | Reject before allocation; close session if stream framing cannot resync | `protocol_errors`, `bytes_in` |
| Producer hangs/stops sending | Tree stays last committed; queries answered locally; actions fail only when socket gone; no core blocking | Session remains until socket close or explicit idle timeout? No idle timeout in 0.5 (a static window may be idle); `Probe` answers local; core health decides |
| Producer floods updates | Apply under per-tick budget; coalesce snapshots/events; ingress/lag bounded | `updates_dropped_stale`, `stale_reads`, existing `Shed` behavior |
| Tree inconsistency (cycle, unknown child, focus gone) | Frame rejected (V-4/V-5); resync required | `protocol_errors` |
| Action without effect | Core sees no update; no invented state; reply `ActionDone` at send | `actions_sent`; core's own confirmation policy |
| Socket path squatting / non-socket file | Refuse startup (error logged), connector inactive | `socket_refused`; user fixes path |
| Different-uid peer connects | Close immediately; count | `foreign_uid_peers` |
| Pid reuse between connectors | `ProcessIdentity` includes `start`; old route retired on app close; different start never matches | `sources_deduped`; I-1 |
| Preemption race | Preferred owner accepted; old actor retired once; loser retries | `sources_preempted`, `sources_retries` |
| Unverified app under default prefer | Refused | `sources_unverified_refused` |
| Browser web app on AccessKit | Refused fail-closed | `sources_web_refused` |
| Core app retirement closes port | Session stops, retires tree; listener keeps accepting | App Gone; no leak |
| Panic in decode/apply | Caught per session (and compile-time no-unwrap); session dropped | `session_panics`; other sessions unaffected |

## 12. Metrics to validate

Δ/absolute gates are measured in interleaved A/B runs on a labelled host (load and governor
recorded), quiet-host procedure `bench/b1/quiet-host.sh`; results kept, never overwritten.
Preliminary targets may be adjusted by the reviewer/perf run before acceptance; the numbers are
gates for 0.5d.

| Id | Metric | Gate | Method |
|---|---|---|---|
| M19-1 | Core dependency isolation | `cargo xtask deps` clean; `gorca-core` path to `gorca-connector-accesskit`/`gorca-sem-accesskit`/`gorca-identity`/`accesskit*` absent; `Cargo.lock` has no `accesskit*` in 0.5 | xtask rule 1/3/14 + test |
| M19-2 | **N2 dual exposure** (private session) | same synthetic app (same pid/start) on AT-SPI + AccessKit socket → 1 app actor, 1 focus utterance, 0 duplicate utterances over 20 focus moves; both `sources.prefer` values and both announcement orders; default owner AT-SPI | private-session harness + presentation log |
| M19-3 | Arbitration table | all cells in §8.2 unit-tested; order independence; preemption retires exactly the old actor; retry succeeds after retire; 0 leaked owners | `gorca-connector-api`/core tests |
| M19-4 | C-1/C-2 | `push` < 1 µs p99; every reply ≤ deadline + 5 ms; local query p99 ≤ 0.2 ms (release) / ≤ 1 ms (debug) | existing conformance kit |
| M19-5 | Update apply | reference tree 10 000 nodes; incremental update ≤ 200 changed nodes p99 ≤ 2 ms; full 20 000-node tree ≤ 100 ms; measured with JSON decode included and excluded | connector bench + perf report |
| M19-6 | Memory | 10 000-node tree + snapshot cache ≤ 32 MiB RSS (measured; report actual); no unbounded growth over 60 s churn | perf harness |
| M19-7 | Event storm | producer 10 000 updates/s for 60 s: ingress bounded, app actor lag p99 unchanged, other apps unaffected, 0 lost focus events, all drops counted | storm harness |
| M19-8 | Malformed/bounds | 10 000 mutated frames + 1 000 invalid trees: 0 panics/aborts; session closes after 3 consecutive invalid; other sessions unaffected; fuzz target | connector unit/fuzz |
| M19-9 | Privacy canaries | password node, X-5 app, X-6 modal, browser web app: 0 canary bytes in logs, explain, diagnostics, presentation log; browser app refused; X-11 sink tests unchanged | canary sweep |
| M19-10 | Zero overhead disabled | no socket, no AccessKit task/thread; focus latency Δp99 ≤ 0.1 ms vs baseline (interleaved, labelled) | perf A/B + process check |
| M19-11 | Config schema 9 | schema 8 fixture migrates to 9 preserving comments/unknown keys; defaults off; invalid path/enum diagnostics; restart notice | config tests + `gorca config check` |
| M19-12 | Mapping + text identity | 100% contract roles/states/properties mapped or listed; golden `SrcRecord`; N-3 text-run churn: 0 spurious `CaretMoved`/`FocusChanged`, container key stable | unit/golden tests |

## 13. Testing strategy

### 13.1 Pure tests (`gorca-sem-accesskit`, no I/O)

- Contract decode/encode round-trip for golden frames; **validation V-1..V-12** property and
  mutation tests (duplicate ids, unknown children, cycles, root/focus missing, non-finite bounds,
  out-of-range text offsets clamped, string caps, unknown state bits/roles/actions, consecutive
  invalid handling is connector-level). A fuzz target (proptest or cargo-fuzz) mutating JSON
  contract frames: 0 panics, only counted errors.
- Tree diff tests: add/remove/move/focus/property/text/caret/selection/live transitions table,
  implicit removal, full tree replacement, multi-tree app, synthetic root, multi-batch coalescing.
- Identity interning unit tests (generation/key uniqueness, re-add after removal, tree replace,
  no packed ids); text flattening and scalar offsets (BMP + astral + U+FFFC), caret clamp; N-3
  text-run churn test.
- Mapping coverage: every contract role/state/property/action; unmapped list; representative
  golden `SrcRecord`s; `gorca-fuse` acceptance tests on the produced records (F1–F19 applicable;
  profile bundle parses; PI `["p0"]`; no AT-SPI quirks); `Role::Unknown` + raw attr.

### 13.2 Connector tests (`gorca-connector-accesskit`, no live session, no D-Bus)

- **In-process `ChannelSource`**: scripted frames → snapshots/events; C-1..C-6 conformance kit
  (`gorca-testkit::conformance`); requests for every `BackendOp`; query answers from the committed
  tree during an in-progress update; coalescing per read batch; snapshot queue full/retry; session
  isolation (one bad producer does not affect another); cancellation/Gone; panic containment.
- **AF_UNIX `UnixSource`**: bind in a temp runtime dir (mode 0700/0600), spawned test producer
  process (Rust test binary or Python helper) speaking v1 frames; `SO_PEERCRED` identity tests
  (same-uid accepted, pid/start verified, unverified when `/proc` unreadable, foreign-uid refused);
  framing errors/oversize/truncated/unknown version/EOF; action frames received by producer;
  slow reader/writer; socket path refusal (existing regular file); socket unlink on shutdown.
- **Identity extraction regression**: move `proc/identity_client/identity_svc` tests with the code;
  AT-SPI connector tests remain green; `gorca-identity` rule 8 clean.
- All tests run in `cargo test` without D-Bus; no test writes to the live session.

### 13.3 Core arbitration, model and config tests

- `gorca-connector-api` arbitration table (every row of §8.2): accept, refuse, preempt, retire,
  unverified preferred/non-preferred, web-app refusal, same-connector duplicate identity, order
  independence, serial non-reuse, C-5 scope reuse.
- `gorca-core` runtime integration (`FakeConnector`/fake AccessKit connector): two connectors
  announcing the same `ProcessIdentity` in both orders → one app actor, one app in
  `shared.apps`/mirrors, preempted actor retired and Reader gets `AppGone`; retry after retire
  succeeds; explain labels `accesskit`/`atspi`; `CoreStats` counters.
- `gorca-config`: schema 9 rows/classify/defaults; migration 8→9 fixture preserving comments and
  unknown keys; `sources` validation diagnostics; `defaults_toml` round-trip; no keymap leakage.
- `gorca-ext-host`: `ConnectorKind::AccessKit` matcher string; existing extension tests unaffected.

### 13.4 Private-session integration (test-engineer, `/live-test` rules)

- **N2 dual exposure** (`tests/harness/accesskit/` or `tests/` using `run-isolated.sh`): a fake app
  process connects to the private a11y bus as an AT-SPI application **and** to the daemon's
  AccessKit socket (same pid/start), exposing the same window/controls in both trees. With
  `sources.accesskit = true`, `sources.prefer = "atspi"` (default): exactly one app actor, one
  focus presentation per focus move, 0 duplicate speech tokens over 20 moves, identical to
  AT-SPI-only baseline. Repeat with `prefer = "accesskit"` and both announcement orders; check the
  scripted app's AT-SPI side is suppressed and the AccessKit side owns it.
- **AccessKit-only and side-by-side**: an app exposed only via AccessKit is read normally (focus,
  name/role/states/value, text read/edit if the test producer supports actions); an AT-SPI-only
  app is unchanged; both apps coexist; `sources.accesskit = false` creates no socket and leaves
  baseline latency unchanged.
- **Privacy**: X-5 app name/toolkit/exe via AccessKit → secret; password node → secret; modal
  dialog → subtree secret; browser web_engine claim → refused (`sources_web_refused`); canary sweep
  in presentation log/diagnostics/explain, 0 hits.
- **No live session**: all runs use unique private runtime dirs/buses; socket tests need no bus;
  `tests/harness/accesskit` scripts follow `run-isolated.sh`/`/live-test` (never touch the live
  a11y bus, `org.gnome.Orca.KeyboardMonitor`, or `IsEnabled`).

### 13.5 N-1..N-4 verification matrix

| Id | What is verified in 0.5 | Evidence / test |
|---|---|---|
| **N-1** | No Newton runtime, no D-Bus session-bus a11y manager, no broadcast `KeyEvent`, no `GrabKeyboard`; only same-uid AF_UNIX with peer credential checks; no key input source | `xtask deps` (no newton/zbus in connector), socket tests, dependency audit, code review; Newton live remains deferred (R5) |
| **N-2** | No 0.16 JSON; versioned contract v1 with strict decode; adapter seam documented; version mismatch closes session | contract codec tests, golden frames, §3.7 review; no upstream accesskit dependency in lockfile |
| **N-3** | `(TreeId, NodeId)` interning, no packed ids; text runs flattened; caret container+offset; key never revived | interning + text-run churn + caret clamp tests; private-session text edit |
| **N-4** | Verified `(pid, start)` dedupe across connectors; preference order-independent; unverified only preferred; no double speech; no node merge | arbitration table, core integration, N2 private-session test, counters |

### 13.6 Gates

Every implementing slice runs `/gate`: `cargo fmt`, `cargo clippy --workspace --all-targets -- -D
warnings`, `cargo test`, `cargo xtask deps` (including the new rule 14 + core-path test and the
existing env/entry/strings/legacy/hostfeature/secret rules), and the extension build. Tests
touching D-Bus/private sessions follow `/live-test`. No `unwrap()`/`expect()` in non-test code
(workspace lint); no AI attribution; commits as the user.

## 14. Slices for 0.5.0

Disjoint paths per slice; slices that share a crate are sequential; 0.5b and the registry/config
parts of 0.5c may run in parallel after 0.5a if they do not touch the same files (the daemon
connector wiring in 0.5c waits for 0.5b). CF-8: only 0.5c touches `gorca-config` schema. `xtask/src/deps.rs`
is edited by 0.5a (sem crate) then 0.5b (identity/connector rules) sequentially.

### 0.5a — Pure contract, mapping and model (rust-engineer)

- **Owns:** new `crates/gorca-sem-accesskit/**` (contract, validate, tree/state, map/roles/states/
  props, record, tables, fixtures, tests; SPDX GPL-3.0-or-later), root `Cargo.toml` (workspace
  member/dependency), `crates/gorca-model/src/event.rs` (`ConnectorKind::AccessKit` only),
  `crates/gorca-ext-host/src/manifest.rs` + its tests (`AccessKit => "accesskit"`),
  `xtask/src/deps.rs` (`NEUTRAL`, `TOKIO_FREE` for `gorca-sem-accesskit`; rule 14 skeleton).
- **Content:** contract v1 types, validation V-1..V-12, diff/event derivation, interning helper,
  text flattening, mapping tables, `normalise -> SrcRecord`, `accesskit` profile bundle, golden
  fixtures, pure fuzz/property tests, FUSE acceptance tests; no I/O, no tokio, no serde.
- **Dependencies:** none (starts immediately). **Exit:** all §13.1 tests green; every contract role
  mapped or on the unmapped list; `cargo xtask deps`/`strings`/`legacy` green; no core import.

### 0.5b — Shared identity + AccessKit connector (rust-engineer)

- **Owns:** new `crates/gorca-identity/**` (moved `proc.rs`, `identity_client.rs`,
  `identity_svc.rs`; `unix` module for peer creds/connect; tests), `crates/gorca-connector-atspi/src/lib.rs`
  re-exports (and any import paths), `crates/gorca-daemon/src/main.rs` + `lib.rs` identity imports/
  notify path (minimal), new `crates/gorca-connector-accesskit/**` (transport, framing, session,
  query, identity, map use, connector impl, tests; test producer lib may live in
  `gorca-testkit` later), root `Cargo.toml`, `xtask/src/deps.rs` (`CONCRETE`, `NEUTRAL`/`TOKIO_FREE`
  for `gorca-identity`, rule 2 `accesskit*` restriction, rule 14 final; core-path test).
- **Content:** v1 JSON codec/limits; `ChannelSource` + `UnixSource` (0700/0600, peer creds, accept
  loop); per-session task/backpressure/coalescing/cancellation/catch_unwind; `AppInfo` assembly and
  identity; all `BackendOp` local answering + action frames; `ConnectorCaps` empty; counters;
  conformance C-1..C-6 tests; socket tests with a spawned producer; identity extraction regression.
- **Dependencies:** 0.5a. **Exit:** connector unit/socket tests green; C-1..C-6 conformance;
  `cargo xtask deps` (including envrule clean for moved identity code); AT-SPI connector tests
  green; no daemon wiring yet.

### 0.5c — Core arbitration, config schema 9, daemon wiring, diagnostics (rust-engineer)

- **Owns:** `crates/gorca-connector-api/src/{registry.rs,connector.rs,lib.rs}` (+ new identity/
  preference types; tests), `crates/gorca-core/src/{runtime.rs,lib.rs,commands/diag.rs}` (+
  `CoreConfig.source_preference`, registrar preemption/`AppGone`, `ACCESSKIT_SOURCE`,
  `SourceDirectory`, explain label; tests), `crates/gorca-config/src/{settings.rs,load.rs,
  patch.rs,lib.rs}` (schema 9, `SourcesSettings`, rows, classify, migration 8→9),
  `crates/gorca-config/tests/fixtures/` (v8 fixture), `crates/gorca-daemon/src/{lib.rs,
  wire_sources.rs,main.rs}` (settings read, socket path from env in main, supervised AccessKit
  connector task, `CoreConfig.source_preference`, seed `ACCESSKIT_SOURCE`), config tests.
- **Content:** §8 arbitration table and preemption in `ScopeRegistry`/registrar; `ConnectorCaps`
  web-app guard; retry/backoff semantics for refused connectors; explain labels; schema 9 keys,
  defaults, classify `(Base,false,true)`, `Apply::Restart` rows/migration/validation; daemon
  start/stop/zero-cost when disabled; safe-mode off; counters.
- **Dependencies:** 0.5a; registry/config parts can start in parallel with 0.5b; daemon wiring
  after 0.5b. **Exit:** §13.3 tests green; schema 8 fixture migrates to 9 preserving comments;
  two fake connectors both orders → one owner; `cargo xtask deps`/`strings`/`legacy`/`/gate` green;
  `docs/config-reference.md` hand-off list for 0.5d (tech-writer regenerates).

### 0.5d — Testkit producer, private-session N2, performance/privacy gates, docs (test-engineer +
tech-writer + reviewer)

- **Owns:** `crates/gorca-testkit/src/{accesskit.rs,conformance.rs}` (fake AccessKit producer:
  in-process + socket; conformance runner additions), `tests/harness/accesskit/**` or
  `tests/accesskit/**` (private-session fake app/producer scripts, N2/dual-exposure, privacy
  canaries), `docs/config-reference.md` (schema 9 regenerated), `docs/reports/` measurement logs;
  no core code except defect fixes in follow-up commits by the owning slice.
- **Content:** run both connectors in a private session with one synthetic app exposed through
  both; verify N2 (spoken once, L1 unchanged) both preferences/orders; AccessKit-only app flows;
  storm/malformed/memory/latency M19-4..M19-10 measurements; privacy canary sweep; rule 14/deps
  proof; schema 9 docs; final reviewer round; update §19/ADR implementation note (orchestrator
  records decisions).
- **Dependencies:** 0.5a–0.5c. **Exit:** M19-2 gate and N-1..N-4 matrix green; all M19 metrics
  recorded with conditions; `/gate`; zero live-session access; docs updated; review has no
  must-fix.

## 15. Future fact sources: 0.5 vs later

The fact runtime (ADR-0024, M23-0) is wired into core/daemon; the 0.5 block adds one **primary**
source, not a non-primary fact source. Explicitly:

| Candidate | In 0.5? | Why / when |
|---|---|---|
| AccessKit-tree connector (primary; test/socket transport) | **Yes** (0.5a–0.5d) | M19 scope; proves core/connector separation and side-by-side dedupe; no Newton dependency |
| Browser add-on bus (M23, Secondary T3) | **No** — later (M23) | Needs M18a `facts` WIT registries, browser join keys (TBD-S3), Flatpak/Snap native-host pid mapping, extension packaging and a much larger privacy surface; the runtime is ready, the source is a separate milestone after M19 |
| Local inference facts (M24/M25, Inferred/Annotation) | **No** — later | Needs `gorca-perceive` sidecar, capture path, calibration and synthetic-node implementation |
| Live scripted/fake fact source | Test-only (`ScriptedSource` fixture, fact conformance kit) | No shipped source needed; tests exercise `FactPort`/runtime without adding a production surface |
| Live graph export (`gorca debug graph-export` live source) | **No** — not a fact source | ADR-0035 GV-1..GV-5 define read-only graph snapshots consumed by the exporter/Phase 4; wiring the daemon live source is a graph-export follow-up independent of Block 4 and must not be smuggled into the source contract |
| Newton live transport | **No** (R5) | Awaits upstream access control (N-1) and a current negotiated wire format (N-2); this ADR leaves the seam (`TreeUpdateSource`, contract v1, adapter) ready |

No ADR-0024 contract change is needed: `FactSource`/`FactPort`/grants for non-primary sources stay
untouched; the AccessKit primary uses the existing primary path (`SrcRecord` + `FUSE` +
`SourceDirectory` name).

## 16. Amendments to earlier ADRs

- **ADR-0001 §4.1/§5.1.** Add `ConnectorKind::AccessKit` (kind string `"accesskit"`); add **C-5b**:
  the registrar applies a source preference over verified `ProcessIdentity`; at most one connector
  owns an app; the preferred source preempts a lower one regardless of arrival order; unverified
  apps are owned only by the preferred source; no view merging. `RegistrarError` gains
  `Deduplicated`/`Refused`; `AppPort` unchanged. `AppIdentity`/`ConnectorCaps`/`ProcessIdentity`
  live in `gorca-connector-api` (not `AppInfo`).
- **ADR-0001 §5.7 (R5).** R5 stands: no Newton runtime dependency, `gorca-connector-newton` is not
  scaffolded. Clarify: `gorca-connector-accesskit` (an AccessKit-tree connector over an in-process
  or local socket transport) is **not** Newton and does not change R5; the key path still uses
  `gorca-input-api::KeyEvent`, never a D-Bus interface. N-1 remains deferred for Newton; N-2
  resolved by contract v1 + adapter seam; N-3 resolved by §5; N-4 resolved for the AccessKit
  connector by §8 (surfaces without app identity remain per-surface/unverified and cannot be
  deduped by identity).
- **ADR-0001 §11.** Add `gorca-sem-accesskit`, `gorca-connector-accesskit`, `gorca-identity` to
  the crate layout; rules: `gorca-sem-accesskit`/`gorca-identity` neutral and tokio-free (rule 1/4);
  only `gorca-connector-accesskit` may depend on `accesskit*` and `gorca-sem-accesskit` (rule 2/10
  analogue, new rule 14); `gorca-connector-accesskit` is concrete (rule 3); rule 6 exception for
  `gorca-identity`'s one `SO_PEERCRED`/connect module.
- **ADR-0022 §2.2 A8.** Implemented: per-app connector dedupe via core arbitration (the preferred
  connector owns the app; one node has one primary); **deferred:** node-level fusion of two
  primaries on `Exact` keys (`MAX_PRIMARIES = 2`/`P1` reserved; a later ADR/Newton bridge may add
  it). Source slot `accesskit` / profile `accesskit` is the primary slot `P0` of an AccessKit-owned
  app, with PI `["p0"]`.
- **ADR-0024.** Implementation note only (no contract change): AccessKit is a Primary source, not
  a `FactSource`; it emits `SrcRecord` via `gorca-sem-accesskit`; `ACCESSKIT_SOURCE` (slot 1) and
  explain labels are added; §2.14 M19 row marked in progress/accepted with 0.5. The future
  secondary sources (M23+) keep the `FactSource`/`FactPort` contract unchanged.
- **ADR-0016 §2.3.** `sources.*` remains privacy and never vendor-set; schema 9's `[sources]` keys
  (`accesskit`, `accesskit_socket`, `prefer`) are `Base` + privacy + restart (not App/Doc) because
  they control a process-wide connector and dedupe policy; future per-scope `sources.browser_bus`
  / `perception.*` opt-ins remain App/Doc per PS-5.
- **ADR-0005 §7 / config.** One schema bump 8→9 (`SCHEMA = 9`, migration 8→9, rows `row_since(...,
  9)`), one PR (CF-8); no keymap/command/report changes.
- **ADR-0010.** No new catalog strings in 0.5 (no announcements).

## 17. Alternatives considered

| Option | Why rejected / chosen |
|---|---|
| Depend on upstream `accesskit` now | Not in the offline registry/workspace; version drift (0.16 vs 0.25, `deny_unknown_fields`), `accesskit_consumer` panics on invalid input, atspi-common text diff O(document). 0.5 defines contract v1 + adapter seam; upstream is added behind the adapter later (§3.7) |
| Consume Newton's 0.16 JSON directly | Pinned stale format, no security, no app identity; violates N-2; live Newton out of scope (R5) |
| Put the normaliser in `gorca-core` or reuse `gorca-sem-atspi` | Violates FS-1/I-2 and SM-4 (AT-SPI-specific semantic tables, attributes, quirks); `gorca-sem-accesskit` is one normaliser for the AccessKit family |
| One `gorca-connector-accesskit` crate for everything | Possible but mixes pure mapping/validation with socket/tokio I/O; splitting keeps mapping fuzzable and tokio-free/neutral like `gorca-sem-atspi` |
| Pack `LocalId = (tree_id << 32) | node_id` | Fails for 64-bit/wide ids and collisions; interning is required by N-3/general AccessKit |
| Expose text runs as nodes | Unstable ids (GTK `(layout<<32)|offset`), cursor jumps on edits; contract flattens runs into the container; container+offset anchors (N-3) |
| Per-node fusion of AT-SPI and AccessKit primaries in 0.5 | Needs two `AppPort`s per app actor, `Exact`-key binding (AccessKit node id in AT-SPI path), two-primary PI rows; not needed for N2 and risks double speech; deferred with `P1` reserved |
| Dedupe inside each connector (each peeks at the other) | Violates connector isolation (C-5/C-6; connectors cannot know other connectors' apps); core registrar is the single owner table |
| First-come-wins dedupe / no preemption | Arrival-order-dependent double-speak risk; `prefer` must be deterministic; preemption reuses the existing AT-SPI re-announce path |
| No identity extraction; duplicate `/proc` checks in AccessKit connector | Two security-critical copies drift; `gorca-identity` is the single implementation |
| Surface = app forever | App identity is needed for N-4/extensions; 0.5 groups one producer connection (pid/start) as the app and trees as windows; surfaces without identity remain unverified/per-surface |
| Socket direction gorca-connects-to-producer | Producer would need lifecycle supervision and bind permissions; gorca listens in its runtime dir (0700/0600) and verifies peers, matching AT-SPI's receives-events role; test producer connects |
| Binary serialization (postcard) for v1 | JSON is debuggable for test producers and `serde_json` exists; header version allows v2 binary if measurement demands it |
| Keep schema 8 and read `[sources]` as raw TOML | Bypasses the settings table, validation, migration and config-reference generation; schema 9 is the documented path (braille precedent) |
| Live source toggle/hot reload | Re-arbitrating owners and restarting a connector live adds races; Base + restart is predictable; disabling is truly zero-cost |
| Allow AccessKit to own web apps without X-10 | Silent privacy regression (private windows undetected); refused fail-closed until a Newton private-window signal exists |
| Add `sources.atspi = false` in 0.5 | AT-SPI is the baseline reader; turning it off would strand normal apps and complicate unknown-app policy; AccessKit-only tests run in a private-session config with a fake app |
| Announce source changes in speech | Developer feature; no user-visible automatic announcement; avoids new `report.*`/catalog keys (owner rule) |

## 18. Consequences

- **Positive:** core stays connector-neutral (proved by rules); a second source can run beside
  AT-SPI with deterministic ownership and no double speech; Newton readiness is concrete (contract,
  identity, transport seam, adapter requirements) without taking a Newton dependency; text
  identity is stable for cursors; privacy guards are explicit and fail closed; mapping tables are
  data and testable; adding secondary fact sources later needs no new design.
- **Costs:** new crates (`gorca-sem-accesskit`, `gorca-connector-accesskit`, `gorca-identity`),
  a schema bump (9) and migration, a core registrar change (identity index/preemption), one small
  `unsafe` module in `gorca-identity` (moved socket helpers), and a test producer/private-session
  harness. AccessKit browser apps are refused in 0.5; pointer `Locate(strict)` on AccessKit apps
  refuses until a verified hit test exists; node-level fusion is deferred.
- **Unchanged:** R5 no-Newton; AT-SPI connector ownership and behavior when AccessKit is off;
  C-5/C-5a for DocSources; ADR-0024 FactSource contract; FUSE layout (`P0`/`P1`); PR-0; no new
  speech.

## 19. Implementation notes

- None yet (no code change). Slices 0.5a–0.5d (§14) record their reports under `docs/reports/` and
  update this section after landing; the slicing/design report for this ADR is
  `docs/reports/2026-12-21-architect-block050.md`. Decisions taken during implementation are
  recorded as one-line entries in `docs/decisions.md`; this ADR's status changes to Accepted after
  review and the 0.5d gates.

## 20. Open questions

- **Q-1 (owner):** confirm `[sources]` key names/defaults and schema 9 (one bump):
  `sources.accesskit = false`, `sources.accesskit_socket = ""` (default
  `$XDG_RUNTIME_DIR/gorca/accesskit.sock`), `sources.prefer = "atspi"`; all Base privacy restart
  keys. Recommended as written (matches ADR-0016 privacy/no-vendor rule and the `[plugins]`
  restart precedent).
- **Q-2 (owner):** confirm the default preference `prefer = "atspi"` and the unverified-app rule
  (unidentified apps owned only by the preferred source; with `prefer = "accesskit"` unidentified
  AT-SPI apps would be suppressed while AccessKit is enabled). Recommended as written; alternative
  is to never suppress AT-SPI (making `prefer = "accesskit"` apply only to identified apps, at the
  cost of order dependence).
- **Q-3 (owner/architecture):** confirm extracting `gorca-identity` (move verified-process logic
  and the identity helper client/server out of `gorca-connector-atspi`, with one rule 6 `unsafe`
  module for `SO_PEERCRED`/non-blocking connect, and passing the notify socket path from daemon
  `main` to keep rule 8). Recommended: one implementation, no drift; alternative is duplicating
  `/proc` checks in the AccessKit connector (rejected here).
- **Q-4 (owner, default proposed):** no speech announcement and no `report.*` key in 0.5 (developer
  feature); the dedupe refusal is visible only in diagnostics/`gorca ctl status` and explain
  labels. If the owner wants a one-time notice when AccessKit is enabled/refused, it needs a
  catalog id and a `report.sources` key (P2).
- **Q-5 (owner, default proposed):** safe mode starts no AccessKit listener (source off in safe
  mode) and logs one info line; `[sources]` changes require restart; AT-SPI stays always on in
  0.5 (no `sources.atspi` off switch). Recommended as written; revisit when Newton becomes a real
  transport and apps may have no AT-SPI path.





