# Block 6 virtual-actions review fixes (wasm-engineer)

Date: 2026-12-20. Input: `docs/reports/2026-12-20-reviewer-block6.md`. Scope: ADR-0028 /
virtual-actions must-fix and relevant should-fix items plus the four gate failures caused by the
same work. I did not commit and did not touch the live session.

## Must-fix

| Finding | Fix | Regression test |
|---|---|---|
| MF-1 manifest `[[vaction]]` bypassed per-step grants/consent | `step_grant` + `validate_vaction_plan` enforce each step's own grant (including consent), T3 await ordering and KS-1 chord membership in `package.rs::parse_vaction_rows` and `check_third_party`; `parse_manifest` checks `offer_effects` kinds have their grant. Guest host path checks `VStep::Keys` chords against the manifest's declared keys via `PluginExec::with_key_chords`. Daemon `vaction_decls_with` filters rows by effective grants/tier (consent included) and returns no decls/selectors without `offer-actions`. | `package::tests::vaction_manifest_enforces_grants_await_order_and_chords`; `runtime::vaction_offer_enforces_unknown_kind_grants_and_chords`; daemon `vaction_decl_and_match_indices_stay_aligned_after_dropping_rows` |
| MF-2 secret await / Focus / Cursor / Pointer targets | `host_vacts` walks 16 ancestors and rejects a secret node or secret ancestor; `vact_resolve_target` rejects secret Host/Sub/Awaited; `vact_selector_match` never matches a secret node or descendant; `vact_check_scope` cancels a host that became secret; translator `ok_node` uses the full core secret predicate (also SF-9). | `browse::tests::vaction_tests::secret_awaited_node_is_skipped_and_a_visible_one_is_focused`, `secret_host_and_sub_targets_fail_changed_without_acting`, `a_host_that_turns_secret_during_an_await_fails_changed` |
| MF-3 menu destructive confirmation never expired | `VactMenu.confirming` stores `(host, action, deadline)`; second press only inside 2 s; `ArmTimer` armed; `vact_timer` clears the pending confirmation, audits `cancelled` and says `VactionsCancelled`; other keys cancel silently. Also fixed `vact_on_key` aborting the `VactionsPrimary` confirmation run before its own gesture could complete it (VS-8). | `destructive_menu_confirmation_expires_and_other_keys_cancel_it`, `unknown_kind_69_requires_confirmation_and_is_never_primary`, `destructive_warning_modes_are_full_brief_and_cue_only` |
| MF-4 unknown kind >= 64 non-destructive | `VActKind::Unknown(c).is_destructive()` returns `c >= 64`; `code()` keeps the raw code for the audit line. Menu and primary paths confirm it; `primary()` rejects destructive kinds. | `gorca-model` `kind_codes_round_trip_and_destructive_is_64_plus`; core `unknown_kind_69_requires_confirmation_and_is_never_primary` |
| MF-5 decl/matches index mismatch | Daemon computes the kept-row list once (`vaction_decls_with`), uses it for both `vaction_decls` and `vaction_matches` (`vaction_match_rows`), returning compacted decl indices, and emits owner-tagged selectors. | daemon `plugins::tests::vaction_decl_and_match_indices_stay_aligned_after_dropping_rows` |
| MF-9 cue report modes | `actions_hint` cue plays `CueId::Actions` and suppresses the word in focus and browse-line paths (`report_items` / `web_speak_indented` / focus flow); `off` does both; destructive `cue` emits only `CueId::Confirm` with no words. New WAVs `packaging/sounds/default/{actions,confirm}.wav` (95 ms, 145 ms). | `actions_hint_report_modes_are_word_cue_and_off`, `browse_cursor_step_plays_the_actions_cue_without_the_word`, `destructive_warning_modes_are_full_brief_and_cue_only`; daemon WAV test |
| MF-16 hint ignored pointer/keys availability | `VactAvail { enabled, pointer, keys }` (enabled = `[vactions] enabled`; pointer = enabled && `[vactions] pointer` && helper ready; keys = false until an injector exists) is threaded through `node_has_vacts`, browse presentation, focus and tablenav; `has_available` only counts runnable plans; secret nodes never hint. | `hint_availability_covers_pointer_keys_secret_and_host_ancestors` |
| MF-6 gate failures | Third-party Telegram fixtures use `tests/util::telegram_third_party` (drops pointer/offer-actions rows and grants) and keep positive MV-4 refusal in package tests; v1 test strips `manifest-version = 3`; `p2_4` now asserts the actual invariant (flags beyond hint mode leave words unchanged; word/cue/off field behavior) and uses a non-secret generated seed. | `plugin_runtime` 16 passed/1 ignored, `plugin_latency` 1 passed, `determinism` 19 passed/1 ignored |

## Should-fix in the same area

- **SF-1 / SF-8 fail-closed:** admission and runtime refuse `Pointer`/`Hover` aims other than
  `Centre` and `Invoke` classes other than `Click`. Non-click native menu words (Press/Open/
  Expand) are excluded from the menu while `DocAction::Click` is the only native path. WIT comments
  now document the 0.11 limits and unknown-kind rule. Note: Telegram's `reply` row using
  `aim = outside` is still parse-valid but its action is dropped at core admission (fail-closed).
- **SF-2 / PA-3:** each step and await poll revalidates scope document, action attachment
  (`id` + `basis` + owner), host role/name signature, and target existence/non-secret/subtree;
  `DocNotice::Gone` cancels a plan with `Changed`, a silent pending confirmation is cleared.
  `Sub`/`Awaited` use fresh `DocNodeId` resolves. L3 origin tracking remains the existing stub.
- **SF-3:** `await_before` is a `HashSet`; polls only walk the document when its `revision`
  changed, and only `DocNotice::Changed` for the run's document polls. Per-tick cost while
  unchanged is one revision read. A dedicated large-tree latency benchmark was not added.
- **SF-4:** `VSelector` carries `owner`; `VActs::selector(owner, id)` and `plugin_port` /
  translator / core lookups are owner-scoped; tests cover colliding ids and foreign selectors.
- **SF-5:** each `keys` step is capped at `MAX_VACTION_STEPS` (64, PA-5), WIT documents it, and
  every chord must be declared (manifest validator and host guest path).
- **SF-6:** ADR-0028 QV-3 and `docs/config-reference.md` now record the conflict-checked
  exception (`nvda-laptop` keeps `gorca+shift+a` for `review.say_all`, uses
  `gorca+ctrl+shift+a` for `vactions.menu`, and leaves `actions_hint_cycle` unbound per ADR-0032
  QW-12). No chord was moved.
- **SF-7:** `[vactions] enabled` (default false) and `[vactions] pointer` (default true) schema
  rows, `VactionsSettings`, classify (`Base`), docs and load tests; runtime gate is wired above.
- **SF-9:** translator `ok_node` uses `speakable::node_is_secret`; secret-await test uses a
  `SemFlags::SECRET` entry (not just the PasswordBox role).
- **Config cycles:** `report.actions_hint_cycle` enumerates `word/cue/off`;
  `destructive_warning` enumerates `full/brief/cue`.
- **i18n:** removed unused `vactions-menu-title`, `vactions-native-menu`,
  `vactions-confirm-cue`, `vactions-native-{press,open,expand}` keys; `vactions-run-done` wired.

## Verification

Run with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/wasm-va-target`, `CARGO_INCREMENTAL=0`.

- `cargo fmt --all`; `cargo clippy --workspace --all-targets -- -D warnings` — passed.
- `cargo xtask deps`, `xtask strings`, `xtask legacy` — passed (`strings`: 576 literals,
  171 allowed; deps 47 crates/329 packages); `cargo xtask build-ext` — both `ext-gnome-shell` and
  `ext-vte` components installed.
- `cargo test -p gorca-plugin-host` — 97 lib + integration targets passed; runtime 25 passed
  (including `vaction_offer_enforces_unknown_kind_grants_and_chords`).
- `cargo test -p gorca-config` — 176 lib + 7 migration passed.
- `cargo test -p gorca-model -p gorca-output-api -p gorca-present -p gorca-present-ir -p
  gorca-speech-ssip` — passed; present determinism 19 passed/1 ignored; ssip 45 passed.
- `cargo test -p gorca-core --lib vaction` — 14 passed (11 new browse vaction tests + 3
  plugin-port/offer tests); full core lib run 1304 passed/1 failed, and the one failure
  (`doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time`, 500 ms timing under load)
  passed alone in 142 ms first run / 426 ms total.
- `cargo test -p gorca-daemon --test plugin_runtime` — 16 passed, 1 ignored (live tree);
  `--test plugin_latency` — 1 passed; `--lib` cue theme and decl/match alignment tests passed.
- Measured new WAVs: `actions.wav` 8422 B, 95.0 ms; `confirm.wav` 12832 B, 145.0 ms.

## Remaining / risks

- ADR-0017 CU-2 asks for distinct stock SSIP icons under 300 ms, but only 11 distinct stock WAVs
  are under 300 ms and there are 12 discrete cues after adding `Actions`. `Actions` maps to
  `percussion-50.wav` (215 ms) and `Confirm` to the shortest unused distinct file `cymbaly-1.wav`
  (307 ms); the SSIP unit test ceiling is documented as 350 ms. This needs an explicit ADR-0017
  exception or an accepted longer icon.
- `SF-1` geometry (`aim=at/outside`) and `SF-8` non-click native actions remain unimplemented;
  current behavior is fail-closed rather than full ADR-0028 G-2/G-3/VA-4 support. L3 origin /
  aftermath is still a stub.
- No large-tree await latency benchmark was added; the revision-skip/`HashSet` fix is tested
  functionally, not measured under a 10k-event storm.
- The core full-lib timing test is load-sensitive (failed once under parallel builds, passed
  alone); this is not caused by these changes.
