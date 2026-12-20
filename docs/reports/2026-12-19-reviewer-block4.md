# Reviewer: Block 4 (`bc797760`) — cues on SD, M14a P7–P8, ADR-0032 IP-3, ADR-0030 LP-c / WIT 0.11, M12, M11 re-check

Date: 2026-12-19. Reviewer of commit `bc79776046137463b58f3cc1c1e1b8b91f682b42` against `8259c9d4`.
No code was modified, no commit was made, and the live session, buses, units and gorca process were
never touched. All reviewer builds/tests/probes ran outside the live session (pure/cargo tests and
an external probe binary under `/tmp`, with `/tmp/reviewer-block4-target` removed after the run).
All commands ran through `. ./env.sh`. Preserved evidence:
`docs/reports/2026-12-19-reviewer-block4-probes/` (logs, `probe/` source, probe output).

The main checkout was dirty with a concurrent ADR-0017 dictionary change during this review
(including an uncommitted `crates/gorca-speech/src/lang.rs` that did not compile under `gorca-core`).
All build/test results below that are attributed to Block 4 come from a clean `git archive bc797760`
export (`/tmp/block4-src`) or a clean clone at `bc797760` (`/tmp/block4-repo`); the dirty-tree log
(`cargo-test-core-lib.log` first attempt is overwritten; `probe-redact-profile.log` was re-run on the
clean export) is not used as Block 4 evidence.

## Verdict: PASS WITH FIXES

The block is architecturally coherent: the cue seam, cue-aware output queue, per-language lane
sequencing and SSIP/voicego restore, WIT 0.11 bump and plugin-host wiring, extent admission/RL-3/
RL-4 and memo, targeted profile editor, site tracking and mode-default latch all build and their
unit tests pass. Rule 12 / `xtask deps`, `fmt`, clippy on the changed crates and the targeted core/
daemon/plugin-host/ext-host tests pass on the clean commit. Three defects are must-fix before this
is accepted: a non-ASCII panic in the diagnostics redactor, stale indices in the duplicate-profile
writer that corrupt another `[[input.profile]]` row, and a schema-1 upgrade path that writes schema 2
without the required `.bak-v1` backup (with a lossy UTF-8 decode on the same path). The M11
must-fixes are otherwise verified fixed and the H3/M2/SELF harness claims are honest; the only
regression in that area is the redactor panic introduced by the MF-3 fix.

## Ranked findings

### Must-fix

#### MF-1 — `gorca-diag` redactor panics on ordinary non-ASCII text (crash/unavailable diagnostics)

- File: `crates/gorca-diag/src/redact.rs:318` (`secret_value_at`).
- What is wrong: the key prefix test is
  `rest.len() >= key.len() && rest[..key.len()].eq_ignore_ascii_case(key)`.
  `rest` is a UTF-8 `&str` and `key.len()` is a byte count; the length guard does not guarantee
  `key.len()` is a char boundary. `redact` is documented as total ("every caller of the bundle
  uses this one path") and is called on journal output, config text, crash reports and presentation
  samples (`bundle.rs:151-201,397,420-448`). A line whose first non-boundary offset falls inside
  bytes 0..8 (the first key is `password`, len 8) panics before any redaction.
- Failure scenario: on a Russian host, `journalctl` output (or a config/crash line) starting
  `я тест password=hunter2` or `обычная строка без ключей` makes `gorca diag` panic and exit 101
  (CLI calls `run_diag_cli` synchronously in `main.rs`); the in-daemon `session.save_diagnostics`
  path gets a `spawn_blocking` `JoinError` and reports `bundle task failed`, so no bundle is
  produced precisely when the user needs one. Even a line with no credential key panics because
  the key scan runs at every boundary.
- Evidence (external probe, `probe-redact-profile.log`):
  `thread 'main' panicked at .../gorca-diag/src/redact.rs:318:43: end byte index 8 is not a char
  boundary; it is inside 'с' (bytes 7..9 of string)` for `"я тест password=hunter2"`,
  `"привет мир и пароль"` (byte 5), `"обычная строка без ключей"` (byte 5) and
  `"密码密码 password=x"` (byte 8); ASCII `"password=hunter2"` still redacts.
  Existing tests are ASCII-only (`credential_shapes_with_slashes_and_quoted_json_keys_are_redacted`
  at `redact.rs:444-467`, `ordinary_text_is_not_touched` at `:469-474`).
- Suggested fix: compare bytes without slicing (`rest.as_bytes().get(..key.len())` /
  `bytes[key_start..].get(..key.len()).is_some_and(|b| b.eq_ignore_ascii_case(key.as_bytes()))`), or
  `rest.get(..key.len()).is_some_and(...)`, and add non-ASCII tests (Cyrillic, CJK, a line whose byte
  8/5 lands mid-codepoint, and a quoted JSON key after Cyrillic text).

#### MF-2 — `edit_input_profiles(Set)` uses stale table indices after collapsing duplicates and corrupts an unrelated profile row

- File: `crates/gorca-config/src/save.rs:355-381`.
- What is wrong: `last` is recorded as the original enumerate index of the last matching table;
  earlier duplicates are collected in `dead` and removed in reverse first. The surviving `last`
  index then points past the end or at a *different* table:
  - `tables.get_mut(idx)` returns `None` when the last match was the final table and earlier
    duplicates were removed, so the requested new mode is silently lost; or
  - when another table follows, `get_mut(idx)` hits that next table and overwrites **its** `mode`.
  The code then writes the value under the wrong key (and no error is returned).
- Failure scenario (probe, `probe-redact-profile.log`):
  - Input: `a(pin-focus)`, `a(addon-keys-off)`, `x(pin-focus)`; `Set(a, AddonKeysOff)`.
    Output: both `a` and `x` have `mode = "addon-keys-off"` — unrelated application key `x` is
    corrupted.
  - Input: `a(pin-focus)`, `a(addon-keys-off)`; `Set(a, PinFocus)`. Output: the surviving `a`
    still has `mode = "addon-keys-off"`; the requested update is lost.
  - Reachable through the public API and through `profile_toggle` when the loaded map has no key
    (e.g. duplicate rows for the scope whose rows are invalid/skipped by the loader, so `Set` is
    chosen and old duplicate rows still match `input_profile_key`).
  Existing test `duplicates_collapse_to_one_entry_on_set_and_all_go_on_remove_and_clear`
  (`save.rs:620-629`) uses `a, a, x` and `Set(a, AddonKeysOff)` but only asserts `len == 2` and no
  diagnostics — it never checks `x`'s or the retained `a`'s mode.
- Suggested fix: after removing `dead`, recompute the target index (e.g. find the matching table
  again in the mutated array, or use `last.map(|i| i - dead.len())` before the borrow; better:
  retain the last match by key after removal), and extend the test to assert every retained row's
  mode and that an unrelated row is unchanged for both the "corrupt next" and "lost update" shapes.

#### MF-3 — IP-3 locked writer upgrades schema 1 to schema 2 without `.bak-v1` and rewrites invalid UTF-8 lossily

- Files: `crates/gorca-daemon/src/input_file.rs:21-25,96-137`; caller
  `crates/gorca-daemon/src/config_task.rs:1140-1200`; CLI caller
  `crates/gorca-daemon/src/input_file.rs:142-205`.
- What is wrong: `gorca_config::edit_input_profiles` returns `SaveResult { text, upgraded_from }`,
  but `EditOutcome` keeps only `{ text, hash }`; `edit_input_profiles_locked` never calls
  `backup_existing` and never checks `upgraded_from`. It also decodes the file with
  `String::from_utf8_lossy` (`input_file.rs:114-116`) and, when the edited text differs, writes
  that lossy reconstruction through `write_atomic_sync` (`:125-133`). Both `gorca input reset`
  (CLI, no daemon) and `ConfigRequest::SaveInputProfile` (core toggle) use this writer.
  The H4 first-save backup rule (ADR-0013 §2.8; `config_task::save`/`write_step` and the
  `first_save_keeps_bak_v1_and_writes_schema_2` test) is implemented only for the older
  `ConfigRequest::Save` path, not for this new writer.
- Failure scenario (probe, `probe-redact-profile.log`): a schema-1 file with
  `[[input.profile]] app = "x" mode = "pin-focus"` is reset with `gorca input reset x` (or toggled
  in the reader). Result: `ok=true`, final file is `schema = 2\n` and `.bak-v1` does not exist
  (`BACKUP PROBE bak-v1 exists=false final="schema = 2\n"`). A schema-1 file with a non-ASCII
  comment/invalid byte and a profile edit is silently rewritten lossily; comments/decor outside
  the edited table are not guaranteed byte-identical if invalid UTF-8 was present.
- Suggested fix: read the original bytes and decode strictly (refuse or preserve non-UTF-8 rather
  than `from_utf8_lossy`); expose `upgraded_from` from `edit_input_profiles_locked`; if it is
  `Some(old)` and the text changes, write `<file>.bak-v<old>` with `create_new` + 0600 + fsync
  before the atomic rename (same helper as `backup_existing`), all inside the `.lock`; make the
  daemon answer `Failed`/backup error if the backup cannot be written. Add a schema-1 test for
  both the CLI locked writer and `SaveInputProfile`, asserting bytes/`.bak-v1`.

### Should-fix

#### SF-1 — Config writes do not share the `.lock`, use a fixed `.gorca-tmp`, and a timed-out input write can still land after a failure reply

- Files: `crates/gorca-daemon/src/config_task.rs:223-250` (`write_atomic`),
  `:882-950` (`write_step`), `:1066-1128` (`save`), `:1140-1200` (`save_input_profile`);
  `crates/gorca-daemon/src/input_file.rs:59-84,96-137`.
- What is wrong: only `input_file.rs` takes the exclusive `flock` on `<settings>.lock`. The global
  settings save and `write_step` (Global and Profile paths) read/check hash and replace the file
  without that lock, so a concurrent `gorca input reset` (CLI, separate process) and a daemon
  `settings.save`/`profiles.save_global` can each read the old text and one overwrites the other
  (lost update; the daemon's hash guard only compares its own snapshot, not the race window
  between read and rename). Both writers also use the fixed sibling name `<settings>.gorca-tmp`
  created with `File::create` (follows symlinks, truncates): two writers can truncate/rename each
  other's temp file, and a pre-existing symlink at `.gorca-tmp` is followed. Separately,
  `save_input_profile` spawns `edit_input_profiles_locked` in `spawn_blocking` under a 2 s
  `WRITE_DEADLINE`; on timeout it replies `Failed` but the blocking job is not cancellable and can
  still write the file, leaving `st.last_hash` stale and the user told the save failed.
- Failure scenario: user runs `gorca input reset x` while a `gorca+ctrl+c` settings save (or
  profile save) is in flight; either the reset or the settings change disappears, or the temp file
  is renamed away before the other renames (ENOENT) / the wrong content is renamed. On a slow
  fsync, a toggle reports "settings could not be saved" yet changes the file; the next toggle
  reports `FileChanged`.
- Suggested fix: one shared writer helper taking the same `.lock` for every settings/profile write;
  unique temp names (`create_new`/`O_NOFOLLOW`, 0600 when creating, preserved mode when existing)
  and fsync+rename; for `save_input_profile`, either keep the lock/hash check and avoid reporting
  failure while the job can still write (or add a generation/cancel check and report timeout
  honestly), and add a concurrent-writer test.

#### SF-2 — Plugin extent claims are per (node, plugin) but tokens share one map; dropping a stale token retires a newer claim, and admission lacks the fact ownership filter

- File: `crates/gorca-core/src/plugin_port.rs:595-600`, `:653`, `:1180-1204`, `:1800-1870`.
- What is wrong:
  - `LiveToken.extents` is a flat `Vec<(u32, bool)>` with no per-claim generation/token id, while
    `extent_claims` stores one entry per `(node, plugin)` (`:653`). `drop_token` (`:1191-1200`)
    removes `key.0` (the plugin id) from `extent_claims[node]` for every node in the dropped
    token's list, without checking whether another live token of the same plugin re-claimed that
    node more recently. A plugin with two live targets (or a re-claim from a newer target that
    attached to a different token) can have a stale token's invalidation/mask/unknown drop remove
    the current claim; `refresh_extent` then retires a live open-ended list.
  - Extent effects are applied without the `owned_by(e.node, target, &reads, targets)` check used
    for facts (`:1654`), and the attachment falls back to `targets[0]` (`:1861-1868`), so a reply
    can record claims on nodes it only read, and multi-target replies attach all claims to one
    token.
  - `stats.extents` increments for both `open_ended` admissions and retractions (`applied` true
    when `had` is true in the `else` branch), so telemetry counts withdrawals as claims.
- Failure scenario: plugin A has token T1 on target X claiming extent on list N; a later reply on
  target Y re-claims N (T2), then a delta/unknown/mask invalidates T1. `drop_token(T1)` removes
  A's claim on N, `refresh_extent` drops the extent even though T2 still lists it — RL-2 loses an
  open-ended extent and the reader may present the list's partial rendered size as complete. An
  untrusted/first-party plugin can also claim an extent on any node it merely read, not only the
  target it reported, and the 64-claim bound is per plugin while stale entries can free slots
  early.
- Suggested fix: track the owning token (or a monotonic claim generation) per `(node, plugin)`;
  `drop_token` removes the claim only when its owner/generation matches; apply the same ownership
  filter to extents (or explicitly document why any read node may be claimed) and attach claims
  only to their owning target; count admissions and withdrawals separately. Add a two-token
  stale-drop/retract test.

#### SF-3 — M12 continuation parts bypass the epoch check and the queue pump; lane-level stops do not clear pending cues

- Files: `crates/gorca-speech/src/lane.rs:576-595` (`on_event`), `:629-646` (`send_next_part`),
  `:370-388` (`cue`), `:706-747` (`pump_cues`), `:887-925` (`exec`).
- What is wrong:
  - On a non-final `SpeechEvent::Ended(id)`, `on_event` calls `send_next_part` immediately from
    the event handler. `send_next_part` clones the stored utterance and calls
    `self.send(cmd, Some((&u, false)))` without `u.is_valid(shared.epoch.current())` (unlike
    `sendable` at `:828-846`) and before `pump` has processed new intents / `EpochAdvanced` /
    `Stop` / `Replace`. A continuation part of an utterance whose epoch has already moved on is
    submitted to the client; the state machine then has to stop/replace it, and if the client
    writer has already sent it, stale audio can play or delay the newer utterance.
  - `exec(Stop/Replace/StopAll)` (`:897-925`) does not clear queued `shared.cues`; the client
    queue's `admit` clears cues on stops (`gorca-output-api/src/queue.rs:67-73`) and `Mute` clears
    them (`lane.rs:340-352`), but a cue still in the lane's queue when an explicit stop/StopAll is
    sent can be drained by `pump_cues` afterwards. The epoch check (`epoch < current`) only drops
    stale-epoch cues, so a same-epoch stop/queued cue leaks.
- Failure scenario: a bilingual utterance's part 1 ends just after a new key press advanced the
  epoch; the `Ended` event is handled first, part 2 is submitted, then `pump` builds a
  `Replace` for the new utterance — part 2 may briefly sound or occupy the writer queue. A cue
  queued for an utterance followed by a same-epoch `StopAll`/pause-interrupt can play after the
  stop.
- Suggested fix: in `send_next_part`, check validity (`u.is_valid(epoch)` / reuse `sendable`),
  or feed a continuation effect through the state machine so epoch/stop ordering is handled in
  one place; clear `shared.cues` in `exec` for `Stop`, `Replace` (stop part) and `StopAll` (and
  count `cues_unplayable`/drop), keeping cues for a new epoch/intent that accompany the replace
  only if they are queued after the stop. Add tests for epoch advance during a multi-part
  utterance and a same-epoch stop with a queued cue.

#### SF-4 — Site URL reporting is asynchronous and carries no navigation id, so a stale URL can be attributed to a new document

- Files: `crates/gorca-doc-source-atspi/src/source.rs:892-900`, `:995-1008`, `:1021-1028`
  (`url_job`), `crates/gorca-core/src/doc_actor/mod.rs:496-528` (`track_site`);
  `crates/gorca-core/src/doc_registry.rs:671-673` (URL reporting always on).
- What is wrong:
  - The AT-SPI source starts `fetch_doc_url` beside the build. If a newer navigation/resync
    produces `Reset { nav_id: N2 }` while the old `url_job` is still pending, the old job's
    answer is emitted unconditionally as `DocDelta::Hint(DocHint::RouteChanged { url })` (the
    hint carries no nav id); `url_refetch` starts a new job only after a flight, and the old job
    is not cancelled or checked against the current navigation.
  - `Actor::track_site` scans the whole batch independently of order: it takes the last `Reset`
    nav and the last `RouteChanged` URL and applies nav clearing first, then `next =
    SiteAddress::parse(u)`. A stale `RouteChanged` in the same or a later batch (from the old
    `url_job`, or any source not serialising reset/url) sets the new document's site to the old
    host/path; `DocNotice::Site` then feeds `doc_sites` used by site triggers and input
    profiles.
- Failure scenario: fast back/forward navigation or a resync while the first URL read is slow;
  the new page is attributed to the previous host/path. A site profile/trigger for the old host
  matches the new page (wrong speech settings/add-on), or the user toggles a site input profile
  and writes a profile for the wrong origin. `report_url` is now set unconditionally at hub start
  (`doc_registry.rs:671-673`, needed for IP-3 site keys), so every document runs this race, not
  only those with Site profiles.
- Suggested fix: include the navigation id/generation in `RouteChanged` (or bind a URL job to the
  `nav_id` it was started for and drop its answer if the nav changed); in `track_site` ignore URL
  hints whose nav does not match the current site/nav, and decide reset-vs-route order from the
  batch order rather than collecting two independent `Option`s.

#### SF-5 — `browse.mode_default` is latched before the site URL can arrive, so a Site profile's `mode_default = "focus"` can be missed

- Files: `crates/gorca-core/src/commands/profiles.rs:545-603` (`doc_mode_default`,
  `first_focus_default`), `crates/gorca-core/src/browse/commands.rs:2224-2254`
  (`DocNotice::Site` only updates `doc_sites`), `:1665-1680`, `:2520-2540`, `:2950-2970`;
  `crates/gorca-doc-source-atspi/src/source.rs:78-82,892-900`.
- What is wrong: `doc_mode_default` resolves `DocFacts.site` from `b.doc_sites` and immediately
  caches the result in `doc_defaults`; `first_focus_default` returns the cached value (and
  `Browse` once present). The source reads the URL beside the build and emits it as a separate
  later batch; the docs can become `FirstUseful` / get first focus before `RouteChanged` reaches
  the actor and the `Reader`. `DocNotice::Site` does not re-evaluate an unset/initial latch.
- Failure scenario: Firefox/Chromium opens a page whose Site profile has `mode_default = "focus"`
  (e.g. `host = "docs.example"`); if first focus/web activation happens before the URL hint, the
  document latches the app/global default (`browse`), and the Site profile's mode_default never
  applies for that document even after the host arrives. Existing tests set `doc_sites` before
  calling `doc_mode_default`/`first_focus_default` (`commands/tests/profiles.rs:253-298,
  303-345`), so this ordering is not covered.
- Suggested fix: defer the latch while the document has no site facts and a Site profile could
  match (or re-resolve on `DocNotice::Site` if the document has not yet been acted on / mode not
  manually changed, keeping DL-1 for later snapshots), and add a test where `DocNotice::Site`
  arrives after first focus.

### Nits

- **N-1 (report/code mismatch, M14a):** `docs/reports/2026-12-19-rust-engineer-m14a-p78.md:17-18,115`
  says URL reporting is enabled only when a Site-trigger profile exists and that a Site profile
  added while a document is open does not turn it on until a new document. `run_hub` now sets
  `set_report_url(true)` unconditionally (`doc_registry.rs:671-673`, for IP-3), making the
  create-time `has_site_profiles()` check (`:422-423`) redundant and the stated limitation stale.
  Code behaviour is justified by UP-1, but the report/tests should be updated; note that every
  document now performs the `Document.GetAttributes` URL read (privacy/overhead is bounded to
  host/path retention in `Reader`; raw URL stays only in the source's current `url`).
- **N-2 (WIT cleanup/report mismatch):** `wit/drafts/gorca-ext-0.11-synth/structure.wit`,
  `-vactions/vactions.wit`, `-warmup/warmup.wit` are still tracked (historical, marked
  SUPERSEDED and pointing at the now-removed `wit/drafts/gorca-ext-0.11/` path);
  `docs/reports/2026-12-19-wasm-engineer-lp-c.md:9-10,37` says the 0.11 drafts were removed. The
  live package `wit/gorca-ext-0.11/` is coherent and tests pass; remove or update the three
  leftover draft files/comments and the report claim (README/CHANGELOG staleness is acknowledged
  in the report at `:225`).
- **N-3 (dead/test-only precedence + duplicate grab effects):** `precedence()` in
  `crates/gorca-core/src/commands/input_profile.rs:84-149` is exported and unit-tested but the
  runtime uses the hand-written `lookup_scope`/`input_profile_after`; keep one source of truth or
  assert equivalence in a test. `input_profile_after` pushes `SetGrabSet` and
  `grab_set_before_speech` twice when `pin_changed || addon_changed` (`:473-485`); harmless today
  but unnecessary duplicate effects and the first set may be superseded immediately.
- **N-4 (M11 reports/counts):** the final M11 artifacts contain 12 result JSONs
  (`SELF,H1,H2,H3,H4,H6,H7,H8,H9,M1,M2,M3`), all PASS; `2026-12-19-lpe-m11-review-fixes.md:225`
  says "11 PASS" while listing 12 names (H8 is host-side, not in `main`'s gate list) — a count
  typo, not a status misstatement. The H4 backup test covers only `ConfigRequest::Save`; see
  MF-3 for the IP-3 writer gap.
- **N-5 (extension manifests):** `crates/gorca-config/src/profiles/ext_manifest.rs:146-154`
  silently drops an `enum` schema with missing/non-array `values` (the `?` on `and_then(Item::as_array)`
  returns before a diagnostic); `config_task.rs:367` marks every manifest from `ext_dir` as
  `ExtTier::FirstParty` (shipped dir today, but third-party package directories are not wired per
  the report); `read_ext_dir` symlink/FIFO checks are metadata-then-open (TOCTOU).
- **N-6 (telemetry/hot path):** `stats.extents` counts withdrawals (`plugin_port.rs:1857`), and
  `VerdictMemo::get` recomputes `list_identity` (ancestor walk up to 32 + `Vec` allocation +
  mutex) for every item lookup (`crates/gorca-core/src/present/position.rs:199-241,301-350`),
  even on cache hits; consider caching identity with the verdict entry for long lists.
  `SiteAddress::from_host_path` hardcodes `https` (`profiles/trigger.rs:216-220`, test/manual only).
  `bundle.rs::read_bounded` checks `symlink_metadata` then opens (minor TOCTOU).

## M11 review must-fix verification (Block 3 follow-up)

The five must-fixes in `docs/reports/2026-12-19-reviewer-m11.md` are verified in `bc797760` code
and preserved artifacts:

| Item | Status | Evidence |
|---|---|---|
| MF-1 default presentation.log leak | fixed | `crates/gorca-daemon/src/diag.rs:66-75,99-108` pass `presentation: None` for CLI and daemon; `gorca-diag` tests pass; final H7/M3 artifacts report no `presentation.log`, manifest `presentation = false`. |
| MF-2 bundle modes/safe creation | fixed | `crates/gorca-diag/src/bundle.rs:25` `O_NOFOLLOW = 0o400_000`, `create_private_dir_all` 0700 (`:261-287`), temp `create_new`+0600 (`:326-332`), entries 0600 (`:340`), fsync+rename; bundle tests and H7/M3 PASS. |
| MF-3 redactor shapes | fixed, but MF-1 above | Slash/Bearer/quoted-JSON tests (`redact.rs:444-467`) and cargo tests pass; the new byte-slice prefix check introduced the non-ASCII panic. |
| MF-4 safe-mode leave outside safe mode | fixed | `crates/gorca-core/src/commands/handlers.rs:307` announces/emits only when `safe_mode_active()` (`:1097`); daemon `lib.rs` leave handler ignores when not safe; core tests and final H6 PASS. |
| MF-5 missing gates / honest statuses | fixed (one H4 coverage gap) | H3 real trap: `crates/gorca-ext-host/src/host.rs:513-516`, `instance.rs:232-245`, `wasm.rs:571-586`; `cargo test -p gorca-ext-host the_test_trap_knob` passed (1 passed). Final H3.json: all five lanes abort <=1s with stall report (0.567-0.828 s) and speak after restart (0.221-0.340 s); plugin trap stayed in process, disabled `ext-vte`, notice 0.163 s, counters faults=3/resets=3/rebuilds=2/disabled=1/degraded=true. H7 daemon scenario real and PASS; H4 first-save test added for `ConfigRequest::Save` (see MF-3 for the new writer). M2 gate is honest: base arm `GORCA_TEST_NO_LIVENESS=1` vs probe arm with liveness, hard checks for lost/false aborts/post-storm/storm, `SKIP` (exit 77) if delta >0.1 ms. Final release run PASS: load 1m 3.55->4.99, dK2=+0.037 ms, dL1h=-0.022 ms, 0 lost, 0 false aborts, 149,854 ev; high-load release run preserved as SKIP dK2=+0.126 ms (load 9.29->4.51); debug-label run PASS preserved. |

SELF gate: preserved final `run.log` shows 15/15 self checks passed (restart-after-70, SIGKILL
fallback, start limit, exit 75 with/without `reset-failed`, clean SIGTERM, watchdog, fallback).
The final harness result is 11 private-session gate entries PASS (SELF, H1, H2, H3, H4, H6, H7,
H9, M1, M2, M3) plus host-side H8 PASS; no SKIP is reported as PASS. F0 quick-wins: `bc797760`
only adds `ReaderEffect::Daemon(_)` to two exhaustive matches (`quick.rs`, `tests/quick.rs:105`);
there is no F0 harness/gate in this commit to audit.

## Verification performed (reviewer, clean `bc797760` export unless noted)

- `cargo fmt --all -- --check`: clean (exit 0, `fmt-check.log`).
- `cargo run -p xtask -- deps` on clean clone `/tmp/block4-repo` at `bc797760`: exit 0 —
  dependency rules ok (47 crates, 327 packages), env/entry/strings (422 literals, 162 allowed)/
  legacy/rule 12/host feature/secret rules all ok (`xtask-gates-clean-clone.log`). Archive without
  `.git` and dirty checkout runs are kept in `xtask-gates*.log` and explained above.
- `cargo clippy --offline --no-deps --all-targets -p gorca-config -p gorca-diag -p gorca-output-api
  -p gorca-speech -p gorca-speech-ssip -p gorca-speech-voicego -p gorca-present -p gorca-core
  -p gorca-daemon -p gorca-plugin-host -- -D warnings`: finished clean in 29.20 s
  (`clippy-changed-crates.log`).
- Unit/integration tests on clean export (jobs 8, dedicated `/tmp/reviewer-block4-target`):
  - `gorca-config`, `gorca-output-api`, `gorca-diag`, `gorca-present`: all passed (361 passed,
    1 ignored timing test; `cargo-test-config-output-diag-present.log`).
  - `gorca-speech`, `gorca-speech-ssip`, `gorca-speech-voicego`, `gorca-output-api`: all passed
    (222 passed, 3 ignored private-server tests; `cargo-test-speech.log`).
  - `gorca-core --lib`: 1261 passed, 0 failed, 6 ignored, 64.48 s (`cargo-test-core-lib.log`).
  - `gorca-daemon --lib`: 107 passed, 1 failed — `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
    (`fifo:15` vs `none`) on this host; `topology.rs` is unchanged by `bc797760` and the failure is
    environmental, not Block 4 (`cargo-test-daemon-lib.log`).
  - `gorca-plugin-host --lib`: 95 passed; `--test runtime lp_c_position`: 1 passed (real guest
    component, 0.11 WIT; `cargo-test-plugin-host-lib.log`, `cargo-test-plugin-host-runtime.log`).
  - `gorca-ext-host the_test_trap_knob`: 1 passed (`cargo-test-ext-host-trap.log`).
- External probe built against the clean export (`docs/reports/2026-12-19-reviewer-block4-probes/probe`,
  output `probe-redact-profile.log`): reproduced MF-1 (4 panics), MF-2 (x corrupted; update lost),
  MF-3 (`bak-v1 exists=false`; final file `schema = 2\n`). Temporary target/source trees were
  removed afterwards.

## Risks / open questions

- The redactor fix must be applied and tested with non-ASCII input; until then M11 MF-3 is
  incomplete and diagnostics are unavailable on Russian journal/config/crash text.
- SF-1/SF-3/SF-4/SF-5 are race/order issues not covered by current deterministic tests; they need
  targeted tests (concurrent writers, epoch advance during multi-part speech, stale URL job,
  site notice after first focus) to avoid regressions.
- M2 PASS is near the 0.1 ms threshold floor (0.037 ms at load 3.55->4.99; 0.126 ms SKIP at load
  ~9); re-run on a quiet host if a margin is required. K2/L1h p99 values (~1.3-2.0 ms) are
  well below the 15 ms budget, but the M2 threshold itself is noise-sensitive.
- Reviewer did not rerun the private-session M11 harness, real speech-dispatcher/voicego e2e
  (`m12_lang_private`, `private_sd`, `real_voicegod` were ignored without private servers), or
  browser/site-trigger e2e; those rely on the implementers' preserved artifacts and the unit tests
  above. Live session/buses were untouched.
- The working tree during the review contained concurrent ADR-0017 edits; the concurrent
  `crates/gorca-speech/src/lang.rs` borrow error is not part of `bc797760`. Re-verify after that
  work settles, and consider adding the non-ASCII redactor test and SF-1 concurrent-writer test
  to the gate.
