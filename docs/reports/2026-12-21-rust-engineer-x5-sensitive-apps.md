# Rust engineer: X-5 sensitive apps, X-6 modal dialogs, MF-R2-2 partial-line copy

Date: 2026-12-21
Base: commit `9247eec6` (working tree, uncommitted)
Scope: ADR-0034 X-5 / S-1..S-7, ADR-0002 X-5 / X-6 / X-11, coordinator addendum MF-R2-2 and the
S-10 X-5 focus regression. No commit, no live-session interaction.

## What landed

### X-5 configuration and identity matching
- `crates/gorca-config/src/sensitive.rs`: `DEFAULT_SENSITIVE_APPS` (KeePassXC, Bitwarden,
  Seahorse, gcr-prompter, pinentry, ssh-askpass, polkit agents), allocation-free
  `SensitiveMatcher` over `app_name`, `toolkit` and verified `exe`, including `flatpak:`/`snap:`
  stripped identities, case-insensitive and bounded by the existing glob limit.
- Schema 6: `[security] sensitive_apps` in `crates/gorca-config/src/settings.rs:1309`, migration
  `5 -> 6` in `load.rs:152`, patch/control/get schema support, `v6.toml` fixture and
  migration/control-plan tests, en/ru catalog help lines. The key is `KeyScope::Base`,
  `privacy = true`: global-file only, never a profile/vendor row, and editable in safe mode so the
  denylist still applies there.
- `crates/gorca-config/src/lib.rs:11` documents the public surface as
  `security.sensitive_apps`, `sensitive-app` glob patterns and `SensitiveMatcher`; this also makes
  the X-5 config surface discoverable to the S-10 probe.

### Application identity to every shared-secret sink
- App actor (`crates/gorca-core/src/app_actor.rs`): reads the denylist from the settings cell
  when the app appears, keeps a sticky latch, and marks every snapshot, batch and fetch reply
  (`secret_snapshot`, `secret_batch`, `sensitive_now`, `app_is_sensitive` at `:196`).
- Runtime fetch path (`crates/gorca-core/src/runtime.rs:1097`): the Reader receives fetch answers
  directly before the app actor's fill loop, so `do_fetch` now checks the application identity and
  the sticky latch, and forces the returned snapshot secret before both the Reader reply and the
  app actor's `ReaderFetch` copy. This closes the X-5 focus/reply history/log/viewer/copy gap
  (`S10|CH4_X5`).
- Fusion writer (`crates/gorca-core/src/app_actor/fuse.rs`): `force_secret` marks records and
  fused entries; `docs` do not need per-snapshot cloning to stay matched by pointer. Existing
  source records are preserved for mirror attachment when they already carry SECRET.
- Document path (`crates/gorca-core/src/doc_actor/`): `DocActorSpec.sensitive_app`, `FuseStage`
  and `Translator` mark source records, synthetic runs and fused entries secret; the translator
  supplies a secret fused entry when a source has no fusion tables (`translate.rs:448,462`), so
  the invariant holds for all document sources. `HubCfg`/`DocRegistry` derive the app flag from
  the shared settings.
- Consumers: speech/say-all (`speakable.rs`), find index (`find/tests.rs`), copy projection,
  elements/chooser sources and labels (`chooser/sources/elements.rs`, `browse/present.rs`),
  speech history via `mark_secret_utt` (`present/flow.rs:676`), and presentation-log redaction
  (`present/log.rs`). X-5 keeps exposed element names in the elements list while suppressing the
  value/find index/text (ADR-0034 S-7).

### X-6 modal prompt subtrees
- App fusion (`app_actor/fuse.rs`) and document fusion (`doc_actor/fuse.rs`) detect structurally
  from the fused semantic record: a password node plus a Dialog/AlertDialog with MODAL marks the
  whole dialog subtree SECRET, including synthetic descendants and nodes arriving later; the mark
  is sticky. Detection uses `rec_is_secret`/`SemRole`/`SemFlags`, never legacy Role/StateSet (the
  legacy gate forbids a fallback).
- Plugin rows for modal subtrees are masked through `PluginBridge::mask_secret`
  (`plugin_port.rs:1956`) before plugins run, dropping text, invalidating derived facts/watches
  and keeping secret rows out of every plugin snapshot.

### MF-R2-2: partial-line copy
- `browse/copy.rs`: copy now classifies complete source document lines with the X-11 stateful
  `SecretLines` filter (`line_classification_text` at `:414`, `seed_secret_lines` at `:500`).
  Secret nodes contribute a sentinel rather than their text, so an inline password node keeps the
  prompt context; output lines map back to source document lines (`line_src`) and every line that
  is secret is dropped, not just the selected fragment. Pathological lines over the cap fail
  closed. Existing X-11 PEM/prompt behavior is preserved.
- Regression tests cover partial selections inside `Password: hunter2`, prompt suffixes, PEM
  blocks, inline password nodes followed by visible text, cross-line prompt windows, and X-5/X-6
  canaries at depth 70 and 512.

## Verification

Commands run with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-x5-target`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`:

- `cargo fmt --all` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test -p gorca-config -p gorca-model` — 181 config lib, 11 control_plans, 10 migration,
  44 model lib, 4 fixture tests passed; 0 failed.
- `cargo test -p gorca-core --lib` — 1519 passed, 0 failed, 10 ignored (66.83 s); includes the
  X-5/X-6 depth 70/512 tests, 19 copy tests, speech/find/elements/history/log tests, app/doc
  fusion tests and the new plugin mask test.
- `cargo test -p gorca-daemon --test control_server` — 17 passed; schema 6 assertions updated in
  `input_file.rs` and `config_task.rs`.
- Daemon lib suite: 197 passed, 1 failed, 1 ignored. The failure is unrelated and pre-existing in
  this environment: `topology::tests::a_missing_rtkit_does_not_stop_the_arm` expects `granted
  "none"` but the host grants `fifo:15`; `topology.rs` was not touched.
- Temporarily appended `tests/chooser/s10_find_ch4.rs` and `tests/chooser/s10_m15_gates.rs` to
  `browse/tests.rs` (the overlay `tests/chooser/run_s10.sh` uses), restored the file afterwards:
  `S10|CH4_X5|PASS|key=security.sensitive_apps parsed; sensitive-app snapshot+entry SECRET;
  speech utterance marked secret; ordinary control visible`.
- `cargo run -p xtask -- deps`, `strings`, `legacy` — all pass. `xtask/strings.allow` gained the
  exact test-only literals in `browse/copy.rs`; no production speech literal was added.

## X-10 and residual notes

- X-10 private/incognito browser detection remains open (ADR-0002 O-5 has no source signal); no
  implementation or speculative detection was added.
- X-5/X-6 marking is sticky for an app/document lifetime. A runtime denylist change is observed
  by the runtime fetch dispatcher and new snapshots through the shared latch; existing mirror and
  document trees are not retroactively re-marked by a live settings reload.
- X-6 structural detection requires the source's semantic record (the fused model); the old
  legacy Role/StateSet fallback was removed to satisfy the legacy gate.
- `docs/config-reference.md`, `README.md` and `tests/settings/README.md` were updated for schema 6
  and the `[security]` block (18 sections / 91 keys); historical reports/ADRs were left alone.
