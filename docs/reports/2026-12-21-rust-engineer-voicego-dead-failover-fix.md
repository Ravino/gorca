# Dead voicego engine did not fail over: root cause and fix

Date: 2026-12-21. Scope: gorca speech clients, failover and lane counters.

## Root cause in gorca

1. **503 was classified as a generic error and the client stayed healthy.**
   voicego answers a `SPEAK` to a dead engine with `225` and then `503-<id> / 503 ERR ENGINE_DEAD`
   (or a bare `503 ERR ENGINE_DEAD` on older builds). `gorca-output-api::track` mapped every
   `4xx`/`5xx` to `SpeechErr::Other("async 503")`, and `gorca-speech-voicego` only set
   `ClientHealth::Down` on socket EOF or write failure. The connection stayed `Ready`, so
   `FailoverClient` (which only switches on `Down` / closed event stream) never left voicego.
2. **Connect probing cannot see a dead engine.** `X-CAPABILITIES` / `X-ENGINES` are derived
   from the cached engine directory; a DEAD engine is still listed as `enabled` with its
   last-known catalogue (`/www/voicego/internal/server/session.go:2501-2516`, docs/platform/
   voicego-protocol.md §5). The handshake therefore succeeds on a server whose engine is dead.
   A reconnect/probe that only connects would mark the dead voicego healthy again and lose the
   next utterance.
3. **`spoken` was a submission counter.** `SpeechLane::send` increments `spoken` when
   `SpeechClient::submit` accepts a command into its queue (that is also what the e2e accounting
   `gorca-bench/src/e2e/account.rs` relies on), so a `SPEAK` later rejected with 503 still showed
   as `spoken:4`. Refused submissions (`Full`/`Disconnected`) already left `spoken` untouched,
   but there was no counter for asynchronous backend failures or failover events.

## Fix

- **Classification** (`crates/gorca-output-api/src/speech.rs`, `src/track.rs`):
  new `SpeechErr::EngineDead`; every 503 path (id-carrying async, synchronous reply, bare
  unsolicited) maps to it. Other 4xx/5xx stay `SpeechErr::Other`.
- **Voicego client health** (`crates/gorca-speech-voicego/src/lib.rs`):
  - Tracks `errors` and `engine_dead` in `VoicegoStats`.
  - After forwarding the `SpeechEvent::Error`, a 503 marks the connection `Down` immediately;
    other speak failures mark it `Down` after 3 consecutive errors with no `Started`/`Ended`
    between them (a successful utterance resets the streak). A `tracing::warn!` records the
    counters once. `submit` then returns `Disconnected`, and failover reconnects.
  - New `connect_checked` / `connect_checked_as` adds a non-blocking, deadline-bounded health
    probe on the connection before returning it: `SET self VOLUME -100`, `SPEAK 1` + `"a"`,
    wait for `702 END` (healthy) or `503` (dead) or another 5xx, then `SET self VOLUME 0`.
    Volume -100 makes the one-letter probe silent; a server that refuses the volume set is
    treated as healthy without probing. `connect` is unchanged for callers that do not need
    the probe.
- **Daemon wiring** (`crates/gorca-daemon/src/lib.rs`): the voicego backend keeps the first
  connection probe-free (normal startup, no extra engine synthesis) and uses `connect_checked`
  for every reconnect and background failover probe. This is what stops a probe from
  "restoring" a dead voicego and makes recovery happen only when the engine actually answers.
- **Failover diagnostics** (`crates/gorca-speech/src/failover.rs`): new `FailoverStats`
  (`fallbacks`, `restores`, `unavailable`, `connect_failed`, `submit_failed`) exposed by
  `FailoverClient::stats()`. Existing notice behaviour is unchanged: one `Fallback` per
  episode, one `Restored` when the checked probe succeeds, in-flight speech reported `Stopped`
  and stale/epoch rules untouched.
- **Lane diagnostics** (`crates/gorca-speech/src/lane.rs`, `gorca-daemon/src/counters.rs`):
  new `SpeechStats::failed` counts `SpeechEvent::Error` (backend-rejected utterances after a
  successful submit); `counters.toml` prints `failed`. `spoken` keeps its accepted-submission
  meaning required by e2e conservation; refused submissions are counted in `submit_failed`
  and never in `spoken`.
- **Testkit** (`crates/gorca-testkit/src/speech_server.rs`): `set_speak_fail(code)` makes the
  mock voicego answer `SPEAK` with `225` followed by `<code>-<id> / ERR ...` (503 engine dead,
  502 internal).

## Tests added

- `gorca-output-api::track::tests::engine_dead_503_is_classified_as_engine_dead` — id-carrying
  async 503, synchronous 503, bare unsolicited 503; 502 stays generic.
- `gorca-speech-voicego::tests`: 503 marks Down and reports `EngineDead`; repeated 502 reaches
  the 3-failure threshold and a successful utterance resets it; `connect_checked` probes at
  volume -100, restores volume 0, rejects a dead engine with `VoicegoError::EngineDead` and
  other probe failures with `VoicegoError::Unhealthy`.
- `gorca-speech::lane::tests::refused_and_failed_submissions_are_counted_not_silent` — refused
  submit is `submit_failed` with `spoken == 0`; async `EngineDead` counts `failed`.
- `gorca-speech/tests/stack.rs::a_dead_voicego_engine_falls_back_to_ssip_and_returns_when_healthy`
  — real socket stack (lane -> failover -> mock voicego/ssip): healthy start, engine dies on
  first SPEAK, fallback notice once, ssip speaks subsequent utterances, no false `Restored`
  while dead, recovery via checked probe restores voicego with one `Restored`.

## Verification

Run with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/rv-voicego-target`,
`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0`,
`CARGO_BUILD_JOBS=6 RUST_TEST_THREADS=6`, `ulimit -r 0` for daemon lib tests (host shell
`ulimit -r` is 95, known topology test gate).

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test -p gorca-output-api -p gorca-speech-voicego -p gorca-speech -p gorca-testkit` —
  32 + 34 + 145 + 8 stack + doc tests all pass.
- `cargo test -p gorca-speech-ssip` — 45 pass (2 private-SD ignored).
- `ulimit -r 0; cargo test -p gorca-daemon --lib` — 207 pass, 1 ignored.
- `cargo run -p xtask -- deps` — dependency/environment/entry/strings/legacy/host-feature/
  secret rules all ok; `strings` and `legacy` individually ok.

## Remaining / unverified

- The real owner voicego instance was not touched (live-session safety). The silent probe was
  verified against `gorca-testkit::MockSpeechServer` and voicego source/protocol docs; a private
  real `voicegod` run with `--ignored` was not done here, so engine-plugin behavior at volume
  -100 should be confirmed on the next real-device check.
- If the startup voicego connection is already attached to a dead engine, the first user
  utterance fails with 503 (no initial probe by design to avoid an extra startup synthesis);
  failover announces "voicego unavailable, using speech-dispatcher" and subsequent utterances
  speak through speech-dispatcher. A probe-free first connect keeps existing daemon/e2e mock
  tests and startup latency unchanged.
- Old voicego builds that answered a volume -100 SPEAK with 502 `ErrSilentSynth` would fail the
  checked probe as `Unhealthy`; current voicego maps dead engines to 503 and handles volume -100
  as silence (docs/platform/voicego-protocol.md §5 note).
