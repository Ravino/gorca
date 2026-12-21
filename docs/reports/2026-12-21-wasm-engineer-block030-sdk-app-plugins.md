# Block 0.3.0: plugin SDK preview and application-scoped plugins (ADR-0031 12d–12g)

Date: 2026-12-21. Owner: wasm-engineer. Scope: ADR-0031 slices 12d, 12e, 12f, 12g and the
M18 plugin SDK preview; slice 12h remains deferred by the owner decision of 2026-10-27.
**Amended 2026-12-21 after the block review:** the M1–M3 and S1–S7 findings and nits N2/N4/N6
were fixed; see `docs/reports/2026-12-21-wasm-engineer-block030-review-fixes.md`. The lines below
that describe the original commit are kept, with the corrected state marked.

## Landed

- **12d SDK/new/build**: `gorca-plugin-host::sdk` emits the pinned WIT 0.11 package, manifest
  schema, generated semantic codes and licenses (`gorca plugin sdk --out DIR`); `gorca plugin new`
  scaffolds a standalone site or app-module project outside the workspace; `gorca plugin build`
  builds wasm32-wasip2, assembles the closed package, checks it and optionally installs/trusts it.
  `docs/guide/writing-a-plugin.md`; CLI parser and `tests/sdk_cli.rs` (G-15).
- **12e notices and residency**: config schema 7 adds `report.addon_found`, `report.addon_changed`,
  `report.addon_incompatible`; core notices announce through the control channel respecting those
  report fields; `trust-unusable` always speaks; daemon emits each found/changed/incompatible
  notice once per `(id, digest)` per session and delivers live notices through a sink.
  `gorca-plugin-host::residency` plans the RS-1 startup share (first-party first, then trusted
  interactive packages with decayed activation count > 0 inside 32 MiB / 50 ms, id tie-break);
  the daemon keeps a per-id activation ledger (noted only for opened entries after the T3 cap,
  half-life 24 h, cap 1024, persistent across entry reloads) and exposes the diagnostics-only
  `residency_plan()`. `CacheDirectory=gorca` was already present in `contrib/systemd/gorca.service`.
- **12f system scopes**: `world = "data"` K0 package support (no component, `scopes.toml` only for
  `[provides] system-scopes`, pinned first-party only), `plugins/system-scopes/` with the closed
  schema-1 data, deterministic pin in `plugins/pins.txt`, build script support for data packages,
  `sysscope` parser/loader M-9 checks, `classify_app` for SS-0..SS-4, fail-closed on missing/pin
  mismatch/unparsable data; MV-9 `system-identity` at check/trust/activation.
- **12g application scopes**: `IdentityEvidence` (Exe name/path, Snap, Flatpak, Desktop) in the
  model and connector (`proc::verified_evidence`, `fetch`, JSON/AppInfo), `ScopeSpec` carries
  evidence, same-uid and terminal flags; daemon matches app selectors against evidence,
  activates trusted app-module packages on `Ordinary` scopes without terminal/secret/system
  classes; `[[watch]]` gains additive `role` and `accessible-id` (the connector reads AT-SPI
  `AccessibleId` into `dom_id`); AP-2 text-only changes never trigger third-party derives on
  document rows (native app rows carry content in `name`); a terminal node in an app scope ends
  all third-party jobs and retracts their live facts; every third-party admission/schedule path
  is gated on it, including in-flight replies, and the runner cancels third parties; app-actor
  `DocumentWeb`/`Iframe` subtrees are opaque to third parties (Document boundary); foreign peer
  references are cut by the connector (Peer boundary). Admin `check`/`trust` load the scopes data
  for MV-9 and fail closed when it is unavailable; the input toggle carries app evidence,
  same-uid and terminal facts; new tests: `sysscope` G-19/loader table, `mv9_check` G-20 admin,
  `plugin_local`
  G-18 and activation G-20, core AP-2/AP-3, watch parser, SDK tests; review fixes add M1/M2/M3,
  G-21..G-25 synthetic/property and S1/S2/S6/S7 regressions.
- Docs/config: config-reference schema 7 and addon keys; README/README.ru, status, phase-3 ledger,
  ADR-0031 slice table and decisions updated.

## Verification

- `cargo fmt --all`
- `cargo clippy --workspace --all-targets -- -D warnings` (green)
- `cargo test -p gorca-plugin-host` (all green; includes sdk_cli, mv9_check, lib 114)
- `cargo test -p gorca-core --lib` (1697 passed, 10 ignored)
- `cargo test -p gorca-config` (all green)
- `cargo test -p gorca-connector-atspi --lib` (228 passed, 3 ignored)
- `cargo test -p gorca-daemon --test plugin_local --test plugin_runtime --test plugin_cli --test plugin_i18n` (green)
- `cargo run -p xtask -- deps`, `strings`, `legacy`, `build-ext` (green)
- `tools/build-plugins.sh` regenerated `plugins/dist` and `plugins/pins.txt`; telegram pin unchanged,
  new system-scopes pin `e29bc0677c5ae9168853c90feadd32fd0887c845c8e599f74fd9aaa84ce08a17`.

## Known limits / follow-ups

- 12h SS-5 credential entry remains deferred; terminal-containing application scopes fail closed
  (`Unknown`; third-party watches, pending work, in-flight replies and live facts end when a
  `terminal` row appears).
- The helper wire still uses the old `ID`/`OK <identity>` reply: class is inferred from the
  identity prefix and a native helper-verified executable has no canonical path on that wire.
  `proc::desktop_attestation` is hardened (root-owned directories/files, quoted `Exec=` parsing,
  field codes, full argv pattern with `argv[0]` program, exact scope suffix) and unit-tested,
  but still not wired into `verified_evidence` because the connector lacks the `interpreters`
  list; flatpak proxy-peer has a synthetic unit test (G-24) and an ignored live probe (V-1).
- RS-1 now has a decayed persistent activation ledger and counts only opened entries; the
  planner remains diagnostics-only: the runtime still instantiates per scope at attach (no
  startup adoption/warm(0) yet).
- `Boundary::Document` is implemented for application trees (DocumentWeb/Iframe subtrees opaque
  to third parties through the bridge opaque set). `Boundary::Peer` relies on the connector
  dropping foreign-bus GetItems/parent references (`fetch/items.rs` tests); there is no
  separate per-peer registry in the app actor beyond one actor/scope per AT-SPI peer.
- G-25's 10k terminal-storm property and AP-2 tests are synthetic bridge/fuse tests; the
  keypress ΔP99 ≤ 0.3 ms measurement and a live flatpak probe were not run. G-17 scale
  (1000+200 manifests, p99 <= 5 us) was not benchmarked.
