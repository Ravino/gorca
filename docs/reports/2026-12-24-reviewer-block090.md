# Reviewer — Block 0.9.0 (Release Candidate) adversarial review

Date: 2026-12-24. Scope: uncommitted working tree on `main` (slices 0.9a–0.9d5; owner moved
0.9d4 to backlog). No code was modified and nothing was committed. The worktree has 303
status entries; final RC gate evidence is
`docs/reports/2026-12-24-test-engineer-block090-results/rc-gates-20261224T142547Z-ZNTXE3/gates-result.json`
(`PARTIAL`; 13 PASS / 5 PARTIAL / 0 FAIL; LC-G4/G7/G8/G9 and STUDY-PROTOCOL partial, 0.9d4
backlog). That disclosure is honest; the findings below are independent of those open partials.

## Verdict

**MUST-FIX (8).** Two are functional defects in the 0.9a GRU path (one empirically reproduced:
a single mixed-context event permanently disables the model), one is a checkpoint write/reset
race, one breaks clean-checkout tests/evidence (new 0.9a/0.9c harness files are git-ignored),
one makes full `Mode::Map` unusable with default keys, one adds automatic speech during
onboarding, one leaves 0.9 contract versions unregistered, and two are false 0.9 documentation
claims / a broken tag-CI lint job.

---

## Must-fix (ranked)

### MF-1 (High, correctness) — Invalid replay entries cause a false validation divergence and permanently disable the GRU model

**Where:**
- `crates/gorca-exp/src/train.rs:926-934` — `validation_baseline_ce` sums `baseline_ce(entry)`
  over **every** validation entry with no `is_valid()` filter.
- `crates/gorca-exp/src/train.rs:936-945` — `masked_logit_ce` returns `f32::NAN` when the
  target slot is not in `entry.mask`.
- `crates/gorca-exp/src/train.rs:799-814` — `finish_batch` calls `rollback_and_disable()` when
  `validation_model_ce` is `None`/non-finite **or** when the baseline CE is non-finite, returning
  `Diverged(ValidationNonFinite)`.
- `crates/gorca-exp/src/train.rs:168-190` — `ReplayEntry::from_event` accepts a target not in the
  candidate mask (`is_valid()` is false at `train.rs:233-237`).
- `crates/gorca-core/src/experience/worker.rs:623-646` — `drain_events` pushes every `Ok(entry)`
  without checking `is_valid()`.
- `crates/gorca-core/src/experience/worker.rs:1286-1296` — `candidates_for_event` selects
  `BROWSE_CANDIDATES` when `event.mode == Browse`, and general candidates otherwise. But
  `crates/gorca-core/src/experience/commands.rs:112-117` accepts any GENERAL/BROWSE navigation
  command as an event, and `Object*`/`Review*` commands are `ContextMask::ANY` (e.g.
  `crates/gorca-core/src/commands/table.rs:1861-1868`, `:1477-1481`), so they execute and are
  recorded in Browse mode while the mask holds only browse commands.

**Concrete scenario.** The default presets bind `object.next` globally (e.g.
`crates/gorca-config/presets/orca-desktop.toml:63`) and review commands are ANY-context. A user
browses a page, presses `gorca+ctrl+right` (`object.next`) or a review key, and the recorded event
has target `ObjectNext` (slot != 0) with the 16-command Browse mask. `drain_events` pushes it as a
replay entry. Once it falls in the temporal validation split (`validation_len = len / 10`,
`train.rs:341-343`), the next training trigger (256 events or 5 s idle) makes the baseline CE
NaN; `finish_batch` rolls back and disables the model **for the session** even though the model
CE is finite and training steps were fine. If the whole validation split is invalid,
`validation_model_ce` returns `None` and hits the same branch.

**Empirically reproduced** (probe `/var/tmp/gorca-mf1-probe`, run with `CARGO_TARGET_DIR=<repo>/target`):

```text
invalid validation entry is_valid = false
replay len=20 train=18 validation=2
validation_model_ce = Some(2.7774405)
prior_baseline_ce per validation entry = [0.9324166, NaN]
outcome = Diverged(ValidationNonFinite), disabled = true, adam_step = 0
control outcome = Applied { loss: 0.0060217665, model_ce: Some(2.8450274), baseline_ce: Some(0.9324166) }, disabled = false, adam_step = 16
```

The probe builds 18 valid Focus/General entries + 1 valid Browse validation entry + 1
`object.next` entry masked with the Browse candidate set (exactly what the worker produces in
Browse). The control removes only the invalid entry and trains normally.

**Fix.** (a) Filter invalid entries in `validation_baseline_ce` and skip/ignore them when
pushing replay (`if entry.is_valid()`), or reject target-not-in-mask in `from_event`; (b) treat an
empty valid-validation set as `NoData`, never as divergence (split into `Option` and only
compare when both model and baseline have valid entries); (c) derive the candidate mask from the
event's actual context and include the actually allowed general commands in Browse, or only
record events whose target is in the context candidate set; (d) add a regression test mixing
`object.next` in Browse with training and assert the trainer stays enabled.

### MF-2 (High, safety/atomicity) — Checkpoint save timeout does not cancel the blocking write; stale pre-reset checkpoint can be resurrected

**Where:** `crates/gorca-core/src/experience/worker.rs:952-981` (`spawn_blocking` +
`tokio::time::timeout(CHECKPOINT_IO_DEADLINE, join)`), `worker.rs:984-1010` (`do_reset`
purge), `crates/gorca-exp/src/codec.rs:514-561` (`write_checkpoint_file` rotate + rename).

**Scenario.** A checkpoint write stalls on slow storage/fsync beyond 750 ms. The timeout drops
the `JoinHandle`, but the `spawn_blocking` task keeps running and still rotates `.exp` → `.exp.1`
and renames the staged pre-reset bytes to `.exp` (`codec.rs:534-547`). If the user then runs
`experience.reset`, `do_reset` purges the checkpoints and reports `persist_ok = true`, while the
timed-out writer can finish afterwards and leave a stale pre-reset checkpoint on disk. On next
start the "reset" scope loads old data. The same gap also allows a later save to race an
unfinished write (two writers on the same `.exp` path). This contradicts ADR-0039 §4.4: "do not
rename on cancelled/errored write".

**Fix.** Pass a cancellation/epoch token (and the reset generation) into the blocking writer and
check it after fsync, before rotating, and before the final rename; or serialize saves/reset
through a dedicated writer task and await/cancel it with a bounded join; never let a timed-out
write publish. Add a test with an injected slow write plus reset that asserts no `.exp` remains.

### MF-3 (High, release/test reproducibility) — 0.9a/0.9c evaluation harness and fixtures are git-ignored and untracked

**Where:** `.gitignore:10` is an **unanchored** `research/` rule, so it matches
`tools/research/` too. `git check-ignore -v` confirms it ignores:
`tools/research/experience/{model_reference.py,SPEC.md,replay_corpus.json,test_vectors.json,reference_eval.json}`
and `tools/research/weights/train_weights_v3.py`. None are in `git ls-files`.

**Impact.**
- `crates/gorca-exp/tests/reference_eval.rs:37-43` reads `replay_corpus.json` and
  `reference_eval.json` from `tools/research/experience/` at test time;
  `crates/gorca-exp/tests/model.rs:41` reads `test_vectors.json`. On a clean checkout / CI / source
  package these tests fail (files absent), so `cargo test -p gorca-exp` and the gate go red.
- `crates/gorca-exp/src/v2_tests.rs:18` embeds `gorca-testkit/fixtures/gorca_weights_v2.gwgt`
  with `include_bytes!`; that file is untracked (not ignored) and must be committed with the
  release commit or the crate does not compile.
- `docs/reports/2026-12-24-rust-engineer-0.9c-evaluation.md:32,114` and the gate JSON cite these
  files; the rust-engineer report already notes `train_weights_v3.py` is ignored.
- `git add -A` will silently omit the ignored files, so the RC commit loses the 0.9a reference
  model/eval harness and the v2 training script.

**Fix.** Anchor the offload ignores to the repo root (`/research/`, `/bench/`, `/refs/` — or add
negations for `!tools/research/**`), or `git add -f` the five experience files and
`train_weights_v3.py`; add `crates/gorca-testkit/fixtures/gorca_weights_v2.gwgt`; run the
`gorca-exp` tests from a clean `git archive`/clone to confirm.

### MF-4 (High, contract/usability) — Full `Mode::Map` has no working default arrows/Enter/Escape, contradicts ADR-0002 §8.2 / ADR-0039 §5.3 and docs; map mode traps the user

**Where:**
- `crates/gorca-core/src/commands/compile.rs:1147-1167` puts every `map.*` command in the
  "unbound by design" list (`by_design`), including `map.move_*`, `map.zoom_*`, `map.activate`,
  `map.exit`.
- The four presets have `[keymap.global]`, `[keymap.browse]`, `[keymap.chooser]`,
  `[keymap.prompt]` only — no `[keymap.map]` — and in Map mode
  `crates/gorca-core/src/mode.rs:304-312` grabs only global chords plus `map_commands`
  (empty by default).
- `crates/gorca-core/src/commands/keys.rs:151-160` handles reserved keys only for `Mode::Chooser`
  and `Mode::Prompt` (Escape/Return); `Mode::Map` has no reserved handling.
- Docs claim the opposite: `docs/user-guide/adaptive-layers.md:336-338` says "arrows skip empty
  cells in O(1)" and lists the map commands as the full map mode; `docs/config-reference.md:572-576`
  says map.* have no default bindings, and `docs/config-reference.md:128` only documents
  chooser/prompt keymap contexts (no `[keymap.map]` help).

**Scenario.** With previews enabled, the user opens the map from the command list (`map.open`).
Mode becomes `Mode::Map`. Arrow keys are not grabbed (they go to the focused application), Enter
does nothing, and Escape goes to the application; the map cannot be moved, zoomed, activated or
exited without manually discovering and binding `map.*` in `[keymap.map]` (undocumented), and the
only escape is reopening the command list. ADR-0039 §5.3 explicitly requires the full ADR-0002 §8
state machine: "arrows skip empty cells, Enter zoom/members, Escape zoom-out/exit"; ADR-0002 §8.2
l.469 maps Escape/Backspace to zoom-out/exit. Tests invoke `CoreCmd::MapMoveUp` directly
(`crates/gorca-core/src/commands/tests/map.rs:748+`), so they do not exercise the key path.

**Fix.** Handle arrows/Enter/Backspace/Escape natively while `Mode::Map` is active (reserved keys
in the input lane/Reader, or a minimal modal map table that does not affect other modes); keep
`map.*` bindable as overrides. Add a test through the real compiled keymap/input lane, and update
the docs.

### MF-5 (Medium-high, onboarding no-auto-speech) — Onboarding config saves trigger an automatic "Settings reloaded" announcement that can clobber the next prompt

**Where:** `crates/gorca-daemon/src/onboarding.rs:390-439` (`patch_config_for_choices` /
`apply_update` replace `gorca.toml` directly under the settings lock);
`crates/gorca-daemon/src/config_task.rs:1340-1362, 2161-2162` (inotify reload with
`LoadCause::FileChanged` because `last_hash` is not updated by this path; watcher started at
`crates/gorca-daemon/src/wire.rs:194`); `crates/gorca-core/src/commands/handlers.rs:1612-1623`
announces `SettingsReloaded` / `SettingsReloadedProblems` on `FileChanged`.

**Scenario.** In the tutorial, the user chooses Language, Keyboard, speech backend/rate/pitch, or
Import/Continue. The daemon writes gorca.toml; the config watcher reloads ~100 ms later and the
Reader announces "Settings reloaded" on top of (and likely cancelling) the next onboarding prompt
(e.g. the keyboard chooser title). Changing speech rate in the Speech step emits the same
unrelated announcement on every adjustment. No test covers daemon write + watcher + Reader
together.

**Fix.** Suppress `FileChanged` reload announcements while `self.onboarding_active()` (or apply
onboarding choices via the config task with a silent/`Saved`-like cause and update its hash).
Add an integration test asserting no extra announcement after an onboarding save.

### MF-6 (Medium, contract) — 0.9 contract versions are missing from the `gorca-layer` registry

**Where:** `crates/gorca-layer/src/version.rs:203-235` (`CONTRACT_TABLE`,
`FROZEN_TABLE_VERSIONS`) contains only the 0.8 rows. Missing: `similarity.v4`, `learned.v2`,
`gorca.weights.v2`, `gist.v1`, `hierarchy.v1` (defined at
`crates/gorca-content/src/similarity.rs:29`, `learned.rs:34,38`, `weights.rs:27,33`,
`gist.rs:15`, `hierarchy.rs:15`). The crate's contract (`version.rs:5-7, 107-124`) says decoding
a `ContractVersion` validates against this registry and fails closed on unknown versions;
ADR-0039 §2 item 3 requires new contract versions to be added. Any envelope/diagnostic that
describes the 0.9c content/weights layer with its real versions will be rejected, and the frozen
table list is stale.

**Fix.** Add `SIMILARITY_V4`, `LEARNED_V2`, `GIST_V1`, `HIERARCHY_V1`, `WEIGHTS_V2` rows and
matching frozen table ids with tests; update `docs/config-reference.md:701-705` accordingly.

### MF-7 (Medium, docs accuracy) — Docs falsely state `report.map_partial`/`report.map_cell` are active in 0.9.0; stale "reserved" claims

**Where:** `docs/config-reference.md:578-586` ("In 0.9.0 the map report paths and map cell
summaries are active"); `docs/user-guide/adaptive-layers.md:355-357` ("now have map paths where a
partial map or cell-member summary is emitted"). Grep confirms no code reads
`effective.report.map_partial`/`map_cell` outside toggle/save/config handling
(`handlers.rs:838,868`; `profiles.rs`; `config`); map commands never emit these notices.
Separately, `docs/config-reference.md:701-712` still says `gorca.exp.v2` (reserved) and
`experience.model`/`map.experience` are reserved/Unsupported, contradicting 0.9.0 implementation.
`docs/user-guide/commands.md:557-559` has no `[keymap.map]` binding example and
`docs/user-guide/ru` has only the index (this one is disclosed).

**Fix.** Correct the 0.9 prose (say the keys exist with no emitting path in 0.9.0, as
`docs/status.md:403` does for 0.8), update the layer paragraph to the active layer ids, or wire
the two emit paths before release.

### MF-8 (Medium, CI) — Tag CI `lint` job cannot see `debian/*.lintian-overrides`; `--fail-on error` will fail on the diverted autostart file

**Where:** `.github/workflows/ci.yml:448-486` — the `lint` job checks out nothing; it downloads
only the `gorca-debian-binary-*` artifact (`.deb`s, `.buildinfo`, `.changes`, logs) and runs
`lintian --fail-on error --show-overrides debs/*.deb`. The overrides live only in the source
tree (`debian/gorca.lintian-overrides:1-11`, `debian/gorca-braille-helper.lintian-overrides`).
Lintian applies `debian/<pkg>.lintian-overrides` from the source tree, not from the `.deb`
unless installed under `/usr/share/lintian/overrides/`; the artifact contains neither.

**Scenario.** On the first `v*` tag, lintian reports the overridden tags. At least
`file-in-etc-not-marked-as-conffile` (error severity) fires for the deliberately
non-conffile `/etc/xdg/autostart/orca-autostart.desktop`; `statically-linked-binary`,
`unstripped-binary-or-object` and `no-manual-page` also fire. `--fail-on error` fails the lint
job; `release` has `needs: [... lint ...]`, so the release job is blocked. Lintian was never run
locally (disclosed in the RC notes), so this is untested.

**Fix.** Check out the repo in the `lint` job (or upload the overrides with the build artifact)
and run lintian from the source root, or install the overrides into the package at
`/usr/share/lintian/overrides/<pkg>`; run lintian once on a locally built `.deb` before the tag.

---

## Should-fix (ranked)

1. **`tools/release/build-debs.sh:108-120` vs `debian/build-payload.sh:265-274`** — when neither
   keyring argument nor `--without-keyring` is passed, the script drops the keyring stanza
   (`:108-112`) but leaves `without_keyring=0` and passes empty `GORCA_DEB_KEYRING_*`; the
   payload build then dies with "archive public key not configured" after compiling. Set
   `without_keyring=1` in that branch (documented commands pass `--without-keyring`, so this is
   the untested omission path).
2. **`contrib/autostart/preinst:20-23`** — if `$REAL` is already diverted by another package or
   `LOCAL`, `dpkg-divert --add` fails under `set -eu` and aborts `apt install gorca`. Detect
   "already diverted by someone else", skip with a clear warning (and decide file placement), or
   document/handle the conflict; add a scratch-DPKG_ROOT test for a pre-existing diversion.
3. **`crates/gorca-core/src/chooser/sources/related.rs:187-199` (`doc_sections`)** — group titles
   take `d.node(s).name` from the section heading/landmark without `speakable::secret` /
   `node_is_secret`, and category titles bypass the per-item secret filter in `item_for`.
   A heading/landmark under a secret subtree (or itself flagged secret) could leak its name as a
   Related category title. Skip secret section nodes (and omit groups with no visible members).
4. **`crates/gorca-core/src/representation/commands.rs:927-931` (`cmd_browse_gist`)** — a document
   with ≥ 512 text-bearing nodes clears all candidates and returns `GistNoContent`/unavailable
   with no disclosure of the limit (the comment says it refuses to summarize a prefix). Return
   an explicit too-large/limit message with the bound, or select a bounded deterministic subset
   and disclose it; add a test with >512 nodes.
5. **`crates/gorca-exp/src/checkpoint.rs:362-366`** — on reload `observations` is reset to 0 and
   `enabled` to true. A warm model is cold for 256 new events after every restart and the
   shrinkage weight restarts at 0; a model disabled by rollback (ADR: disabled for the session)
   revives after restart. This is asserted as intentional in
   `worker.rs:2097-2098`, but user benefit is lost; consider persisting observations/session
   count (or using `total_events`) and document the choice. `_last_day` (`checkpoint.rs:263`) is
   decoded and ignored.
6. **`crates/gorca-core/src/onboarding/flow.rs:602-615` + `crates/gorca-core/src/commands/keys.rs:41`**
   — Escape is consumed globally while onboarding is active, even inside a non-onboarding
   `Mode::Prompt` or chooser; `onboarding_skip` closes only `Mode::Chooser`
   (`flow.rs:142-150`), so Escape in a prompt skips the tutorial and leaves the prompt open.
   Limit the global Escape skip to the onboarding chooser/practice steps (or exit Prompt too).
7. **`crates/gorca-daemon/src/takeover.rs:421-446`** — `enable` writes the marker before the
   portable mask/entry; a failure writing those files reports failure but leaves the marker on,
   so the next login can take over without the user-level files (partial state). Write files
   first then marker, or roll back the marker on error.
8. **`crates/gorca-core/src/map/mode.rs:513-575` (`build_content_submap`)** — synchronous
   `SomMap::build` of up to 256 vectors on the Reader lane during `map.zoom_in`, with no cancel
   or deadline; move to the map worker or bound/document the stall. Also
   `map/commands.rs:349-370` (`map_sync`) returns true when no visible cell remains after a
   generation refresh, leaving an empty map open; exit with `MapUnavailable` instead.
9. **`crates/gorca-core/src/hints.rs:161-198`** — `PluginHints::set`/`retract` clone the whole
   `BTreeMap` per hint; a plugin emitting many hint facts causes O(N²) cloning in the merge
   path. Batch/retry under one `rcu` update, or use an update queue.
10. **`crates/gorca-core/src/onboarding/flow.rs:560-599`** — `onboarding_on_command` advances
    practice on the command id even when the command was unavailable/disabled (e.g.
    `browse.map`/`browse.experience_map` with previews off says unavailable, then "Correct").
    Check the command actually executed / restrict to default-available commands.
11. **`crates/gorca-daemon/src/onboarding.rs:66-90` (`from_options`)** — Orca path ignores
    `XDG_DATA_HOME` (hardcodes `$HOME/.local/share/orca/...`) while `from_env` honours it; both
    `import-orca` and daemon onboarding use `from_options`. Unify.
12. **`crates/gorca-exp/src/checkpoint.rs` decode canonicality** — `_last_day` is not checked
    against `updated_day` (encode only `debug_assert`s), and Adam powers are recomputed; minor
    canonicality gap. Also `eval.rs` `bootstrap_delta_ci` counts invalid entries as 0 delta;
    filter them once MF-1 is fixed.
13. **`tools/release/debian.md` / `docs/status.md` / checklist** — status still says "RC gates
    pending" and CHANGELOG heading "(unreleased; RC gates pending)" although the final gate run
    is now `PARTIAL` (13/5/0); keep the RC notes truthful by citing the run id and partials.
14. **`xtask/src/deps.rs:39-40, 938-955`** — rule 17 comment and the unit-test graph omit
    `gorca-map` even though `EXP_ALLOWED` includes it; update both to match.
15. **`contrib/autostart/preinst` `--add` when Orca is missing** — creates a diversion with no
    file moved; fine on install (dpkg creates the file), but check the non-conffile override and
    `dpkg-divert --rename` interaction in a clean chroot (piuparts remains unrun).

## Verified / no finding

- GRU: deterministic element-wise functions, exact BPTT/Adam formulas, gradient clip, non-finite
  guard and rollback on non-finite, 5 ms training slices, checkpoint header/dims/bounds/SHA-256
  canonical checks, 4 MiB caps, v1→v2 migration, `.exp.1` fallback, 0600/0700, no text/trace
  (canary 0), predict p99 measured 2.384 µs (≤100 µs target), key→speech Δp99 0.008 ms.
- Experience map: 24-dim context vector, section bounds/validate, totals/ordering checks,
  round-trip/corruption/NaN tests; map labels catalog-only; members live and privacy-filtered;
  scope-gone/privacy-revoked/reset exits; no automatic speech; O(1) visible-cell steps; zoom,
  members, lens, where-am-I, focus, exit paths; truth separation (no facts/phi/psi).
- Learned v2 / similarity.v4: version/operator/similarity pairing enforced fail-closed in
  `validate_header`; attention tensors required for v2; missing/mismatched packs fall back
  closed; `weights verify` prints actual format in text and JSON; no pack bundled.
- Louvain/hierarchy: deterministic integer gain, tie rules, bounded nodes/edges/levels/sweeps,
  no self-edges, duplicate edges summed, singleton fallback; `gist.v1` deterministic MMR with
  secret/redacted exclusion and scope/length disclosure; plugin hints provenance/T2-T3 hedging,
  no override of labels/order, retraction on token drop/mask/evict/node release/reset; 2-hop alt
  remains offline-only and runtime rejects `max_content_hops > 1`.
- Debian: five-package control/FHS/Recommends, static-musl check, helper path, takeover file
  install and non-conffile handling, reproducible build knobs, no private key in repo, keyring
  build requires an explicit public key or `--without-keyring`; two clean builds reproduced
  hashes (docs/release/debian.md).
- Takeover: P-15 verified reversible restore byte-identical, dispatcher only stops gorca units,
  never kills by name; Orca import read-only, 1 MiB cap, dry-run no writes, clamps, backup,
  atomic replace, `imported_from` marker.
- Onboarding: trigger matrix (`GORCA_ONBOARDING`, private-session quiet default, safe mode),
  atomic 0600 locked writes, corrupt reset with diagnostic, resume, skip, five practice steps,
  CLI `tutorial`/`onboarding start|reset|status`/`help`/`doctor`; i18n en/ru key and placeholder
  parity holds; command table 356/317/39 counts match docs; 0.9d4 backlog and unqualified pack
  caveat are disclosed; LC-G4/G7/G8/G9/STUDY partials are recorded in the gate JSON.

## Risks / open questions

- MF-8 depends on lintian tag severities (lintian is not installed locally; I could not execute
  it). The override-visibility defect is certain from the workflow; the exact first tag failure
  set should be confirmed with one local lintian run.
- MF-4: project policy says preview commands ship with no default bindings; the fix must not
  regress that for other modes. Handling arrows/Enter/Escape only inside `Mode::Map` satisfies
  both ADR-0002 §8.2 and the no-default-grabs policy. Confirm with the owner/architect whether
  Map-mode keys are intended to be reserved or user-bound.
- MF-3: if `tools/research/experience` is intentionally not shipped, the two `gorca-exp`
  integration tests and the reports must stop depending on it; otherwise anchoring `.gitignore`
  is preferable.
- MF-5 and MF-6 were verified by code path (not by an end-to-end private-session run); MF-1 was
  empirically reproduced. No broad test/gate run was performed; `rc-gates` final run remains the
  authoritative evidence baseline.

---

## Re-check 2026-12-24 (after fixes; static read + targeted tests)

Scope: re-check of the 8 must-fix findings and selected should-fix items against the updated
worktree. No code modified; nothing committed. Final evidence file inspected:
`docs/reports/2026-12-24-test-engineer-block090-results/rc-gates-20261224T152230Z-reUT6s/gates-result.json`
(`status: PARTIAL`; 18 gates: 13 pass, 5 partial — LC-G4, LC-G7, LC-G8, LC-G9, STUDY-PROTOCOL —
0 fail; `manual_checks` disclose unmeasured suggestion-query p99/checkpoint reader stall,
SIGSTOP/SIGKILL, Shell 49 unverified, v2 pack local-only, 0.9d4 backlog). Matches the report.

Targeted tests run (all passed):
- `cargo test -q -p gorca-exp --test behavior --test model` — 12 + 8 passed.
- `cargo test -q -p gorca-exp --lib guarded_write_never_publishes` — 1 passed.
- `cargo test -q -p gorca-core --lib timed_out_checkpoint_save` — 2 passed.
- `cargo test -q -p gorca-core --lib map_mode_context_grabs_default_navigation` / `map_state_machine_matches_adr_0002` — 1 + 1 passed.
- `cargo test -q -p gorca-core --lib onboarding_config_reload_does_not_announce` /
  `escape_in_a_prompt_cancels_the_prompt_and_keeps_the_tutorial` /
  `practice_does_not_advance_on_unavailable_preview_commands` — 1 + 1 + 1 passed.
- `cargo test -q -p gorca-layer --lib` — 67 passed.
- `dh binary --no-act -p gorca` lists `dh_lintian -O-pgorca` (overrides installed in `.deb`).

Per-MF verdicts:
- **MF-1 FIXED.** `crates/gorca-exp/src/train.rs:312-322` (`ReplayBuffer::push` rejects
  invalid entries), `:936-951` (`evaluation_valid` + filtered `validation_baseline_ce`),
  `:805-816` (no valid validation set is skipped, not divergence), `:888-905` (CE ignores
  invalid entries); `crates/gorca-core/src/experience/worker.rs:643,691` filter before push;
  regressions `crates/gorca-exp/tests/behavior.rs:656,701`; behavior/model tests pass.
- **MF-2 FIXED.** `crates/gorca-exp/src/codec.rs:518-616` (`CheckpointGate` token/epoch/cancel),
  `:636-709` (commit under gate; cancelled/superseded token never rotates/renames; temp removed);
  `crates/gorca-core/src/experience/worker.rs:959-1020` (timeout cancels token), `:1023-1028`
  (reset invalidates epoch before purge); tests codec:1482 and worker:2422,2467 pass.
- **MF-3 FIXED in worktree.** `.gitignore:7-9` anchored (`/bench`, `/refs`, `/research`);
  `git check-ignore -v` returns rc=1 for the five `tools/research/experience/*` files,
  `tools/research/weights/train_weights_v3.py` and `crates/gorca-testkit/fixtures/gorca_weights_v2.gwgt`
  (5,147,680 B); all are still `??` untracked and must be included in the release commit (no
  longer ignored, so `git add` picks them up). Residual action: commit/force-add check.
- **MF-4 FIXED.** All four presets ship `[keymap.map]` defaults (e.g.
  `crates/gorca-config/presets/orca-desktop.toml:201-215`); `compile.rs:1140-1168` keeps only
  `map.open`/`map.exit`/`map.source` unbound; `map/commands.rs:349-369` exits an empty refreshed
  map with `MapUnavailable`; `commands.rs:452-456` Enter in members activates; compile test
  `compile.rs:2305` and state-table test `commands/tests/map.rs:536` pass; docs updated
  (`adaptive-layers.md:559-560`, `config-reference.md:129-131,573-581`).
- **MF-5 FIXED.** `crates/gorca-core/src/commands/handlers.rs:1620-1623` suppresses `FileChanged`
  announcements while `onboarding_active()`; regression
  `crates/gorca-core/src/commands/tests/onboarding.rs:393` passes (announces again after the
  tutorial ends).
- **MF-6 FIXED.** `crates/gorca-layer/src/version.rs:180-207,218-233,237-263` registers
  `GIST_V1`, `HIERARCHY_V1`, `SIMILARITY_V4`, `LEARNED_V2`, `WEIGHTS_V2` and their frozen table
  ids; tests at `:318-324`; 67 layer tests pass; xtask rule 17 includes `gorca-map` and its test
  graph (`xtask/src/deps.rs:167-178,951-964`).
- **MF-7 FIXED.** `docs/config-reference.md:584-591,707-712,718-722` and
  `docs/user-guide/adaptive-layers.md:359-361` now state only `report.map_fallback` has an emit
  path and list the 0.9 contract versions/active layer ids. Minor residual doc staleness:
  `docs/plan/checklists/0.9.0.md:26` still says lintian not run locally and `CHANGELOG.md:28,76`
  repeats it while `docs/release/debian.md:167-174` and `docs/release/0.9.0-rc-notes.md:23`
  record lintian 2.122 exit 0; sync before tag (non-blocking).
- **MF-8 FIXED.** `.github/workflows/ci.yml:441-459` checks out the source tree and lintian
  runs on the `.deb`s; `dpkg -L debhelper`/`dh binary --no-act` confirm `dh_lintian` installs
  `debian/*.lintian-overrides` into `/usr/share/lintian/overrides/<pkg>` at package build; docs
  `docs/release/debian.md:141-143,167-174` record the local lintian 2.122 rc=0 run. I did not
  independently rerun lintian on a `.deb` (no built `.deb` in the tree; source build is ~14 min).

Should-fix items verified fixed in passing: `tools/release/build-debs.sh:108-113` sets
`without_keyring=1` before env; `contrib/autostart/preinst:20-32` refuses foreign/LOCAL
diversions before unpack with owner/target; `chooser/sources/related.rs:178-205` skips secret
targets and secret section titles; `representation/commands.rs:972-980` emits `GistTooLarge(-max)`;
`checkpoint.rs:263-269` validates `last_day == updated_day`; `flow.rs:599-625` keeps Escape for
Prompt/other choosers; `daemon/onboarding.rs:80-90` uses `opts.data_home`; practice matches only
default-available commands (`flow.rs:543-550`, test at `commands/tests/onboarding.rs:444`).

**Residual blocker: none for the 8 must-fix items.** Release-commit checklist: include the
untracked `tools/research/experience/*` (5 files), `tools/research/weights/train_weights_v3.py`
and `crates/gorca-testkit/fixtures/gorca_weights_v2.gwgt`; sync lintian wording in CHANGELOG and
checklist. Verdict after re-check: **accept (must-fix items resolved)**.
