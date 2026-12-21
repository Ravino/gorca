# Block 0.3.0: plugin SDK preview and application-scoped plugins (ADR-0031 12d–12g)

Date: 2026-12-21. Owner: wasm-engineer. Scope: ADR-0031 slices 12d, 12e, 12f, 12g and the
M18 plugin SDK preview; slice 12h remains deferred by the owner decision of 2026-10-27.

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
  the daemon keeps activation counts and exposes `residency_plan()`. `CacheDirectory=gorca` was
  already present in `contrib/systemd/gorca.service`.
- **12f system scopes**: `world = "data"` K0 package support (no component, `scopes.toml` only for
  `[provides] system-scopes`, pinned first-party only), `plugins/system-scopes/` with the closed
  schema-1 data, deterministic pin in `plugins/pins.txt`, build script support for data packages,
  `sysscope` parser/loader M-9 checks, `classify_app` for SS-0..SS-4, fail-closed on missing/pin
  mismatch/unparsable data; MV-9 `system-identity` at check/trust/activation.
- **12g application scopes**: `IdentityEvidence` (Exe name/path, Snap, Flatpak, Desktop) in the
  model and connector (`proc::verified_evidence`, `fetch`, JSON/AppInfo), `ScopeSpec` carries
  evidence, same-uid and terminal flags; daemon matches app selectors against evidence,
  activates trusted app-module packages on `Ordinary` scopes without terminal/secret/system
  classes; `[[watch]]` gains additive `role` and `accessible-id`; AP-2 text-only changes never
  trigger third-party derives; a terminal node in an app scope ends all third-party jobs and
  retracts their live facts (fail closed until 12h). Admin `check`/`trust` load the scopes data
  for MV-9; new tests: `sysscope` G-19/loader table, `mv9_check` G-20 admin, `plugin_local`
  G-18 and activation G-20, core AP-2/AP-3, watch parser, SDK tests.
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
  (`Unknown` / third parties ended).
- The helper wire still uses the old `ID`/`OK <identity>` reply: class is inferred from the
  identity prefix and a native helper-verified executable has no canonical path on that wire.
  `proc::desktop_attestation` is implemented and pure-tested-ready but not wired into the helper
  request path; flatpak proxy-peer verification (AS-4 / V-1) is not separately probed live.
- RS-1 is a residency planner and activation counter; the runtime still instantiates per scope
  at attach (no persistent startup `.cwasm` instance adoption/warm(0) yet).
- Per-peer opaque boundaries (AS-3) reuse the existing frame/opaque mechanisms for document
  scopes; full cross-peer boundary enumeration for application trees was not added in this round.
- G-17 scale (1000+200 manifests, p99 <= 5 us) was not benchmarked; the host/identity indexes are
  the same O(1) lookups as 12b.
