# M15 S-9a — Virtual selection, ClipboardSink core and info.clipboard (rust-engineer)

Run date: 2026-12-19 (report path per plan: 2026-12-21). No commits made; no live
session touched; builds used `CARGO_TARGET_DIR=/tmp/gorca-s9a-target` with
`CARGO_INCREMENTAL=0` and dev/test debug info off. The shared worktree had
concurrent S-8/S-10 builds and tests running throughout; the load effects on
timing tests are recorded under Verification.

## Landed

- **Clipboard core** (`crates/gorca-core/src/clipboard.rs`, new):
  - `ClipText` (`Arc<str>`, 4 MiB UTF-8 cap, `Debug` prints only
    `ClipText(<redacted>, N bytes)`); `ClipError` unit variants with no transport
    message/content; `ClipboardSink` (`set_text`, `get_text`, `watch_owner`).
  - `ClipQueue`: one in-flight request, one pending (newest wins, older in-flight
    superseded), stale `req` ignored, per-operation TTL (`WRITE_DEADLINE` 500 ms,
    `READ_DEADLINE` 250 ms). `ClipboardState` also holds the 500 ms
    `NATIVE_COPY_WINDOW` and the `forget_spoken` privacy flag.
  - Reader integration: `clipboard_write` / `clipboard_read` dispatch through the
    one queue; `on_clipboard_done` / `clipboard_timer` ignore stale/superseded
    answers and still start a pending request; `say_copy_error` maps unavailable
    vs failed; `info.clipboard` marks content sensitive (`sensitive_utt`,
    `no_history`, viewer gate, `forget_spoken` so it is not in history, viewer,
    diagnostics or repeat-last); failures are ordinary messages.
- **Copy projection** (`crates/gorca-core/src/browse/copy.rs`, new):
  - Pure deterministic `project(&WebDoc, lo, hi)` with `CopyProjection`:
    inline text, block newlines, table rows `\n` / cells `\t`, embedded newlines,
    control generated names only as the whole marker-node contribution, sensitive
    nodes and their structural breaks omitted, X-11 secret lines dropped via
    `find::SecretLines`; empty → "no selection", sensitive-only → "nothing to
    copy", over `MAX_CLIP_BYTES` → `too_large`.
- **Selection model** (`browse/mod.rs`, `browse/commands.rs`):
  - `BrowseSettings.selection_model` and `BrowseState.model` default `Virtual`,
    seeded from `browse.selection_model` by `with_web`/`sync_selection_model_from_settings`
    (profile settings win until the user toggles in the run).
  - `virtual_copy_gate_open`: `mode == Browse ∧ web mode == Browse ∧ model == Virtual
    ∧ focus is the browsed document` (SM-7).
  - `browse.copy` calls `web_copy_cmd(false)` (refuses when the gate is closed, so
    a stale grab cannot copy); `browse.copy_as_text` calls `web_copy_cmd(true)`
    in either model.
  - Toggle in Native→Virtual clears native copy/probe state and refreshes grabs;
    Probe success sets Native, mirrors, refreshes and sends `SetGrabSet`.
  - `RuntimeGate::VirtualCopy` (`0b10`; `RuntimeGate::ALL` has 2 bits);
    `refresh_open_gates` combines pointer + virtual bits; called on mode epoch,
    settings reload, toggle/probe, selection done, web sync and pointer gate
    changes; `web_sync` pushes `SetGrabSet` when the bit changes.
  - Native copy detection on unswallowed PassToApp Ctrl+C (`keys.rs`); owner
    change within 500 ms while still Native says "copied" per
    `editing.announce_clipboard`.
- **Commands** (`commands/table.rs`, `spec.rs`, `compile.rs`, `handlers.rs`,
  `mode.rs`, `mouse.rs`): `browse.copy` and `browse.copy_as_text` Implemented
  (261 + debug count; `browse.copy`, BROWSE_ONLY, gate `VirtualCopy`, max_press 1;
  `browse.copy_as_text` unbound); `info.clipboard` and `speech.copy_last`
  Implemented; presets bind `"ctrl+c" = "browse.copy"` in all four keymaps
  (`nvda`/`orca` × desktop/laptop); toggle help wording updated to native vs
  virtual selection.
- **Extension / review hooks**: `ChooserEffect::CopyText` and speech-history
  Enter (chooser list and action) route through the same queue; speech history
  is marked sensitive so it is excluded from the list. `speech.copy_last` refuses
  a sensitive utterance ("not copied, protected text"). Review copy marks are
  still `Planned(M4)` (ADR-0035 S-14c has nothing to hook yet); no extension WIT
  `clipboard.write` effect exists in the current ext API.
- **Runtime wiring** (`runtime.rs`): `Core::with_clipboard_sink`, two-task-bounded
  `spawn_clipboard` with deadline pre-check + `gorca_rt::with_deadline` (hung
  sink future dropped at the deadline and answered `Timeout`); owner watch is a
  separately owned `JoinSet` task (`watch_owner` future) cancelled when the
  Reader loop stops.
- **i18n** (`en`/`ru` `text/commands/system/web.msg`): clipboard copy result,
  protected-text, unavailable, nothing-to-copy, empty, plural summary, copy
  command help and toggle wording; web selection wording now says "native
  selection"/"нативное выделение".
- **Tests**: new `commands/tests/clipboard.rs` (read privacy incl. history 0,
  viewer private, last-spoken None; long summary and ×2 full read; empty/failed/
  timed-out read; shared queue latest-wins; hung write deadline; announce
  setting; speech copy sensitive/plain; extension copy); `runtime.rs` tests for
  hung sink timeout and owner-watch cancellation ownership; `browse/tests.rs`
  (default/toggle, Ctrl+C grab set + native owner-change, copy projection + Native
  mode); `commands/compile.rs` SM-7 over presets × layouts × modes × models;
  `browse/copy.rs` fixtures (blocks, tables, embedded newlines, structural breaks,
  markers, nameless marker, password secret/sensitive-only, X-11 token, empty,
  determinism, oversize); updated command-list counts and exhaustive matches.
- **Allowlist**: added non-speech/test literals from `copy.rs`, `clipboard.rs` and
  `runtime.rs` to `xtask/strings.allow` (`strings` now ok).

## Verification

All commands ran from `<repo>` after `. ./env.sh` with the temp target above
unless stated otherwise.

| Check | Result |
|---|---|
| `rustfmt --edition 2024 --check` on every S-9a file (final) | clean |
| `cargo clippy -p gorca-core --all-targets --offline -- -D warnings` (after final edits) | pass |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` (final) | pass |
| `cargo test -p gorca-core --lib --offline` (final, quiet enough load) | **1486 passed, 0 failed, 8 ignored** |
| `cargo test -p gorca-core --lib --offline` (earlier under concurrent S-8/S-10 builds) | **2 failed, 1482 passed, 8 ignored** — see preserved failing run below |
| S-9a focused filters after final edits (`clipboard`, `browse::copy::`, selection/toggle/owner/CTRL tests, SM-7, speech-history Enter) | all pass (22 clipboard filter tests, 11 copy tests, 4 browse flow tests, 1 SM-7, 1 history Enter, 6 runtime tests) |
| `cargo test -p gorca-config -p gorca-i18n --offline` | pass (all suites, 0 failed) |
| `cargo run -p xtask --offline -- deps` | all rules ok (dependency/environment/entry) |
| `cargo run -p xtask --offline -- legacy` | ok (legacy/host feature/secret) |
| `cargo run -p xtask --offline -- strings` | ok (1105 literals, 221 allowed) |
| Private-session / D-Bus tests | not run for S-9a: no daemon sink exists until S-9b; SM-3..SM-6 / W6 / CH4 Shell-helper runs belong to S-9b/S-10 |

### Preserved failing full-core run (load conditions)

Command: `cargo test -p gorca-core --lib --offline` with
`CARGO_BUILD_JOBS=6`, while S-8 clippy/tests and S-10 release builds/private
session were running (`loadavg ≈ 9.8`). Result: `1482 passed; 2 failed; 8
ignored`:

```
chooser::s6::ch1_synchronous_large_source_needs_the_background_key_build
S6|CH1_sync_10k|FAIL|p50_us=2243 p99_us=15745 p99.9_us=15745 min_us=1338
max_us=15745 ceiling_us=5000 target_us=2000 samples=40 source=ListSource
doc_actor::fuse::tests::a_plugin_name_reaches_the_browse_line_and_quick_navigation
assertion `left == right` failed: Some("Observed label") vs Some("Bob!")
```

Neither test exercises S-9a code. Re-running the fuse test alone immediately
afterwards passed (`1 passed; 0 failed`); both are load/interference candidates
and must be re-checked in a quiet run. (The failing run was not deleted or
overwritten; the numbers above are the preserved result.)

## Contract for S-9b (daemon / helper client)

1. **Implement `ClipboardSink`** (`crates/gorca-core/src/clipboard.rs:140`) over
   `gorca_shell_helper::ClipboardClient`:
   - `set_text(req, text, deadline)` → `client.set_text(text.as_str(), deadline).await`,
     map `ClipboardError` one-to-one to `ClipError` (same 10 unit variants;
     discard helper error strings, never log content).
   - `get_text(req, deadline)` → `client.get_text(deadline).await`, then
     `ClipText::new` (map overflow to `TooLarge`; empty string is valid).
     Pass the core `deadline` through unchanged; do not add another retry beyond
     the helper's own rate-limit retry.
   - `watch_owner(notify)` → return a cancel-safe future that calls
     `client.subscribe_owner_changed(deadline)` and loops `watch.next().await`,
     calling `notify()` on each verified `ClipboardOwnerChanged`; on end/failure
     retry with bounded backoff inside the future (helper v3 simply never sends
     the signal). The runtime owns this future in its `clipboard_watch` JoinSet
     and drops it when the Reader loop stops, so do **not** spawn an untracked
     task inside the sink. `notify` only wakes the Reader (non-blocking).
   - Install with `Core::with_clipboard_sink(Arc<dyn ClipboardSink>)` before any
     clone of `Shared`/`Core::run`; without a sink, virtual copy and read answer
     `Unavailable` ("clipboard not available").
2. **Critical daemon gated-chord compilation**: `crates/gorca-daemon/src/config_task.rs`
   currently builds `ModeKeys.gated` with `gated_chord_grabs(..., ModeKind::Focus,
   ...)` only (lines 207–223). It must also compile `ModeKind::Browse` for
   `RuntimeGate::VirtualCopy` and merge/deduplicate the resulting chords into the
   `GatedGrabs` entry for that gate (one entry per gate; `add_open_gates` has no
   mode field). Otherwise the Reader opens the gate bit but Ctrl+C is never in
   the wrap grab set in the real daemon. Add a config-task/daemon test proving
   Browse `VirtualCopy` chords reach `ModeKeys.gated`.
3. **Reader messages already exist**: owner notifications arrive as
   `ReaderMsg::Background(BackgroundMsg::Clipboard(ClipboardMsg::OwnerChanged))`;
   answers arrive as `ClipboardMsg::Done { req, result }`. The runtime already
   enforces deadlines and task ownership; no further daemon→core channel is
   needed beyond installing the sink.
4. **Privacy**: core marks clipboard reads sensitive and forgets last-spoken;
   sink/helper must not log content, errors carry no content, and `ClipText`
   `Debug` stays redacted. Never clear the clipboard; a failed write leaves the
   old contents intact.
5. **Tests for S-9b/S-10**: private-Shell helper SM-3..SM-6, W6 ≤ 50 ms and
   CH4 secret canary runs; daemon sink error/deadline/cancel tests; S-10
   acceptance rows after S-9b lands. Use `tools/private-session.sh`, never the
   live session.

## Risks / open questions

- S-9b is not wired, so private-session SM-3..SM-6, W6 and the full CH4 canary
  sweep were not run here; unit/CH4 coverage is projection/secret/read-privacy
  only. S-10 must not mark those met until S-9b exists.
- Review copy marks remain `Planned(M4)` (ADR-0035 S-14c); the queue entry point
  is `Reader::copy_text_to_clipboard` (and `clipboard_write` behind it).
  Extension WIT has no `clipboard.write` effect yet; `ChooserEffect::CopyText`
  is routed through the queue.
- X-5 sensitive apps and X-6 modal prompt subtrees are not separate predicates
  in `WebDoc` copy projection; it relies on the existing `speakable::secret`
  (`SemEntry` secret/taint/role) for the published mirror. Verify when X-5/X-6
  reach `WebDoc` as secret entries.
- The helper's owner watch must not spawn an untracked task; the `watch_owner`
  future contract is part of S-9b's structured-concurrency obligation.
- Concurrent S-8/S-10 work was present in the shared worktree. An accidental
  `cargo fmt` invocation reformatted the untracked S-8 file
  `crates/gorca-core/src/chooser/sources/elements.rs` (whitespace only; content
  not edited). S-9a files pass `rustfmt --check`; the shared full-core run under
  load had the two unrelated failures preserved above.
