# Block 7 adversarial review — commit `b075f934` (M14 Control1, M15a chooser/prompt, ADR-0029 synthetic nodes, WIT 0.5, gate cleanup)

- **Reviewer:** reviewer (read-only; no source edits, no commits)
- **Range inspected:** current tree at `b075f934` (including the cumulative Control1/M15a work from `a17ab7b4..b075f934`)
- **Constraint compliance:** all runtime checks used a dedicated `CARGO_TARGET_DIR=/tmp/rev-b7-target` and were cleaned afterwards; D-Bus tests ran inside `tools/private-session.sh --no-display --quiet`; no live bus, desktop process, grab or owned name was touched.
- **Reports cross-checked:** `2026-12-20-lpe-m14-s3457.md`, `-lpe-m14-e2e-bugfixes.md`, `-test-engineer-m14-e2e-rerun.md`, `-rust-engineer-m15a-s13.md`, `-s2.md`, `-s4.md`, `-lpe-m15a-s6-fixes.md`, `-test-engineer-m15a-s6.md`, `-wasm-engineer-adr0029-synthetic-nodes.md`, `-rust-engineer-gate-cleanup.md`, ADR-0011, ADR-0029, ADR-0034.

## Verdict

**PASS WITH FIXES** — four must-fix defects, ten should-fix findings, five nits.

The bulk of the implementation is sound: targeted unit suites pass (including 1403 core tests, 184 daemon lib tests with `ulimit -r 0`, 17 Control1 D-Bus integration tests in a private session), workspace clippy is clean, the gate rules pass without weakening them, and the ADR-0029 model/translator work has real bounds and tests. The must-fix defects are localized contract/data bugs, not architectural problems, but they include a silent profile-rename save loss, a broken safe-mode global Save contract, raw unresolved extension chooser labels in the shipped WASM path, and CTL-4 speech from Control1 content edits.

---

## What I verified (measured)

All commands run after `. ./env.sh`, with `CARGO_TARGET_DIR=/tmp/rev-b7-target`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_BUILD_JOBS=8`.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | rc=0 |
| `cargo clippy --offline --workspace --all-targets -- -D warnings` | rc=0, finished in 35.96 s |
| `cargo run --offline -q -p xtask -- deps` | rc=0: dependency rules ok (47 crates, 329 packages), environment rule ok, entry rule ok, strings ok (1075 literals, 206 allowed), legacy ok, host feature ok, secret ok |
| `cargo test -p gorca-model --lib synth` | 2 passed |
| `cargo test -p gorca-ext-api --lib` | 13 passed |
| `cargo test -p ext-gnome-shell --lib` | 17 passed |
| `cargo test -p gorca-config --all-targets` | 178 + 11 + 9 passed |
| `cargo test -p gorca-plugin-host --lib package::tests` | 27 passed |
| `cargo test -p gorca-core --lib` | 1403 passed, 0 failed, 6 ignored (68.39 s) |
| `cargo test -p gorca-daemon --lib` (first run) | 183 passed, 1 failed: `topology::tests::a_missing_rtkit_does_not_stop_the_arm` (`topology.rs:1151`: `fifo:15` vs `none`) |
| `ulimit -r 0; cargo test -p gorca-daemon --lib` | **184 passed**, 0 failed (2.77 s) — host RT-limit environment only, matching the wasm/gate reports |
| `tools/private-session.sh --no-display --quiet -- cargo test -p gorca-daemon --test control_server` | **17 passed**, 0 failed (1.24 s) |
| `cargo test -p gorca-input-api --lib` | 69 passed |
| `gorca-ext-host` unit/integration tests | Not rerun: the link step failed with `clang: Bus error` because my tmpfs target filled `/tmp`; environment-only, target cleaned. Code reviewed statically and cross-checked against the preserved S-6 attempt logs. |

Disposition of the S-6 evidence:

- `docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-181229-2619449` was recorded at `dc8b628d` + a 10-file overlay, not at `b075f934`. Eight overlay files match the current hashes; `crates/gorca-core/src/chooser/reader.rs` (`f8dcbe…` vs current `7e38bc…`) and `crates/gorca-core/src/commands/tests/chooser_prompt.rs` (`39e2ee…` vs current `8411a1…`) differ. The final commit therefore has no preserved end-to-end S-6 matrix; my current-tree core/daemon unit runs do pass the S-6 tests.
- No preserved artifact exists for the S-4 “WASM 5/5” row (see MF-3).
- `/tmp/rev-b7-target` and all reviewer temp scripts/logs were removed; `/tmp` is back to 12 GB free and `/` to 7.2 GB free.

Gate cleanup check: `xtask/strings.allow` and `xtask/src/envrule.rs` additions were inspected. `crates/gorca-core/src/chooser/s6.rs` is `#[cfg(test)] mod s6;` (`crates/gorca-core/src/chooser/mod.rs:10-11`), so the whole-file string allowance and env exemption are test-only; the other allowances are internal diagnostics/detector patterns and the extension’s message-catalog title is not exempted. No production rule is weakened. `xtask deps` passes cleanly.

---

## Must-fix findings

### MF-1 — Pure profile rename (and manual pure delete) is silently lost or reported as “nothing to save”

**Severity:** must-fix (data loss / false success)

**Locations:**
- `crates/gorca-core/src/commands/profiles.rs:211-235` (`save_note` never reads `deltas.renamed`)
- `crates/gorca-core/src/commands/profiles.rs:1086-1113` (manual `profiles_save` omits both `deltas.renamed` and `deltas.deleted`)
- `crates/gorca-core/src/commands/control.rs:173-176` (`control_save` returns empty success when `note.global == false && note.profiles.is_empty()`)
- `crates/gorca-config/src/control.rs:1034-1070`, `:1075-1101` (rename/delete set `deltas.renamed` / `deltas.deleted` only)
- `crates/gorca-daemon/src/control/mod.rs:807-818` (`Profiles.List` marks a pure rename `dirty = true`)
- `crates/gorca-config/src/profiles/edit.rs:730-745` (`plan_save` correctly includes renames, but it is never reached)
- `crates/gorca-config/src/control.rs:1341-1376` (`dirty_map` also omits renamed/created/deleted profile ids)

**Concrete failure scenario:**
1. User opens Settings → Profiles, renames an existing profile `Firefox` to `Firefox 2`, and changes nothing else.
2. `Profiles.List` returns `dirty = true`, so the GUI enables Save.
3. User presses Save (`Root.Save`). `save_note` sees no global delta, no profile key delta, and no `deltas.renamed` entry, so `note.profiles` is empty. `control_save` replying `Diags([])` (success) without ever contacting the config task.
4. The file on disk is unchanged; `deltas.renamed` remains and the profile is still dirty. After a reload or restart the old name `Firefox` reappears — the user’s rename is lost despite a successful Save reply.
5. Manual `settings.save` (`profiles_save`) does the same and says “nothing to save”. It also omits `deltas.deleted`: pressing `settings.save` after `Profiles.Delete` on an existing profile leaves the file on disk until a Control1 `Root.Save` is issued.

The e2e scenario does not catch this because `Profiles.Rename` is immediately followed by `SetPin` (`tests/settings/e2e_control1_gui.py:1930-1961`), so a non-empty global delta exists and the early return is bypassed; deletion is tested only through Control1 `Root.Save` (`:1962-1978`).

**Suggested fix:** make `save_note` and `profiles_save` share one `SaveNote` builder that includes `deltas.renamed` (and `deltas.deleted` in `profiles_save`), or derive the condition from `deltas.is_empty()` / `plan_save` reachability. Add reader-level regression tests for a pure rename + Control1 Save, a pure rename + manual Save, and a pure delete + manual Save; assert the file text changes on disk.

---

### MF-2 — Safe mode’s “global L5 edits and Save work” contract fails in the real daemon

**Severity:** must-fix (explicit ADR/test/report contract; settings cannot be repaired in safe mode)

**Locations:**
- `crates/gorca-daemon/src/lib.rs:766-775` — safe mode sets `opts.config_path = None`
- `crates/gorca-daemon/src/wire.rs:96-99` — config task `source.path` is therefore `None`
- `crates/gorca-daemon/src/config_task.rs:1574-1578` — `save_profiles` returns `ProfileSaveOutcome::Failed { done: 0 }` whenever `source.path.is_none()`
- `crates/gorca-core/src/commands/control.rs:227-267`, `:173-176` — global `Set` is accepted in safe mode and marks the global delta dirty; `Root.Save` sends `SaveProfiles`
- `crates/gorca-core/src/commands/profiles.rs:1500-1506` — `Failed` is mapped to the `io` diagnostic
- `crates/gorca-daemon/tests/control_server.rs:739-772` — the test uses `fake_reader`, which forwards `Save` to `ops` without executing `save_profiles`, and only asserts the request was forwarded (`:835-837`); it never proves a file is written
- `tests/settings/e2e_control1_gui.py:2120-2145`, `:3277` — safe-mode e2e checks refusals/sensitivity, never global Save
- `docs/reports/2026-12-20-lpe-m14-s3457.md:25-26` — claims safe mode allows reads/global L5 repairs

**Concrete failure scenario:**
1. Daemon starts in safe mode (`--safe-mode` or the sticky crash marker). `opts.config_path` is cleared; `ConfigTask.source.path == None`.
2. Settings app (or `gorca ctl`) performs `Settings.Set("global", "speech.rate", 55)` — safe mode allows it (by design in `control_set`) and reports no diagnostics.
3. User presses Save. `control_save` sees global dirty, sends `SaveProfiles`; `ConfigTask::save_profiles` returns `Failed { done: 0 }`; the Control1 reply contains an `io` error and nothing is written. The user cannot repair a bad global setting in safe mode, contradicting ADR-0011 §2.9 (`docs/adr/0011-settings-control-boundary.md:577`) and the LPE report.
4. There is also a design contradiction inside the ADRs: ADR-0011 says global L5 edits/save work so settings can be repaired, while ADR-0013’s safe-mode description says “default config” and the daemon follows ADR-0013.

**Suggested fix:** decide the contract and make code, docs and tests agree. If ADR-0011 is authoritative, keep a write path for the global config in safe mode (source path retained with extensions/plugins still off, default profile/config fallback as appropriate) and add a real-daemon e2e assertion that safe-mode global Save writes and reloads. If ADR-0013’s “default config” wins, refuse global `Set`/`Reset`/`Save` in safe mode with `Error.Unavailable("safe mode")`, correct ADR-0011, the unit test (which currently asserts acceptance), the LPE report and the GUI safe-mode scenario.

---

### MF-3 — Extension chooser titles/categories are raw encoded message references, unbounded, and break WASM/native parity; the reported WASM 5/5 is not reproducible

**Severity:** must-fix (visible broken labels in the shipped WASM path; trust boundary/sanitisation gap; report claim contradicts code)

**Locations:**
- `extensions/ext-gnome-shell/src/notifications.rs:476-485` — returns `i18n::msg(NAME, "chooser-title")` and `i18n::msg(NAME, "chooser-category")` (encoded references)
- `crates/gorca-ext-api/src/lib.rs:48-60` — `i18n::msg` encodes namespace/key/args separated by `U+001E`; contract says the core resolves references in the UI language
- `crates/gorca-ext-host/src/host.rs:625-635` — wraps `src.title` and category titles in `ChooserTitle::text(..., None)` without `resolve_for`/`restrict_to`, sanitising or length capping
- `crates/gorca-core/src/chooser/types.rs:49-54` — `ChooserTitle::Text::rendered` returns the raw `Arc<str>`
- `crates/gorca-core/src/chooser/reader.rs:303-317`, `:324-326` — uses `rendered(lang)` directly for title/status; `present.rs:196` `title_text` does the same
- `crates/gorca-ext-host/src/wasm.rs:925-940` — WASM `list_sources` passes raw strings through
- `crates/gorca-daemon/src/shell_policy.rs:59-68` — native fallback uses catalog titles (“notifications”, category “history”)
- `extensions/ext-gnome-shell/i18n/en.msg:4-5` — extension category text is “notifications”; `crates/gorca-i18n/catalog/en/system.msg:249-251` native category is “history”
- `extensions/ext-gnome-shell/tests/shell_notifications.py:245-248` — asserts `"notifications"` appears in chooser speech
- `docs/reports/2026-12-20-rust-engineer-m15a-s4.md:74`, `:80-81`, `:103-105` — claims the WASM run produced the same speech and 5/5 checks
- `crates/gorca-ext-host/tests/s4_chooser.rs:114-152` — only asserts source name/item label, never the title/category

**Concrete failure scenario:**
1. `ext-gnome-shell` is loaded as a WASM component (its `ext.toml` declares `backend = "wasm"`, and `--ext-dir` points at a 0.5.0 build). `ExtHost::chooser_sources` registers the source with `ChooserTitle::Text("\u001eext-gnome-shell:chooser-title")` and the category with `"\u001eext-gnome-shell:chooser-category"`.
2. The user opens `notifications.list`. Chooser presentation and `where-am-i` speak/braille the raw control-character-prefixed reference instead of “notifications”/“уведомления”; the extension’s catalog entries (`chooser-title`, `chooser-category`) never take effect. `shell_notifications.py`’s `"notifications" in speech` check cannot pass on that loaded-WASM path without also matching an unrelated field, so either the reported WASM 5/5 actually ran the native fallback (and did not exercise WASM) or the result predates the encoded `i18n::msg` titles.
3. Native fallback and extension path disagree: native category is “history”, extension category is “notifications”; the claimed identical speech (`…1 of 1, history, 1 item`) is false for the extension source even after resolving the title.
4. Host passes arbitrary extension strings from `list_sources` directly into `ChooserTitle::Text` with no `resolve_for`/own-namespace restriction, no control-character sanitisation and no length cap; a buggy or hostile extension can inject control characters or very long labels directly into speech/braille. Other extension-originated data is resolved/sanitised at the host boundary (e.g. `host.rs:823` command help), so chooser titles are an omission, not a deliberate exception.

**Suggested fix:** resolve extension message references at the host boundary (or model them as an extension-message title resolved at render so language changes apply): `resolve_for` own namespace, `restrict_to`, sanitise control characters and cap length for title/base/category/help from `list_sources` and `list_page`. Align native and extension category/title texts (`history` vs `notifications`) or make the parity test assert the actual localized strings. Add `s4_chooser.rs` assertions on `source.title().rendered(...)` and category text. Re-run `shell_notifications.py` on a loaded-WASM 0.5.0 `--ext-dir` path and preserve the log; correct the S-4 report’s WASM row.

---

### MF-4 — Control1 content edits make the Reader speak “settings reloaded”, violating CTL-4

**Severity:** must-fix (explicit no-speech invariant on every Control1 keymap/dictionary/symbol edit)

**Locations:**
- `crates/gorca-daemon/src/config_task.rs:1954-1967` — `finish_content` calls `self.reload(st, LoadCause::FileChanged)` after every successful content edit
- `crates/gorca-daemon/src/config_task.rs:1290-1300` — the hash short-circuit does not stop this reload for keymap edits because `keymap_edit` (`:1969-2005`) never updates `st.last_hash`; dictionary/symbol edits change the raw hash too
- `crates/gorca-daemon/src/config_task.rs:1838-1949` — all six content-edit dispatch arms call `finish_content`
- `crates/gorca-core/src/commands/handlers.rs:1288-1292` — `LoadCause::FileChanged` calls `announce(&reloaded, fx)`; only `LoadCause::Explicit` with a pending control reload is silent
- `crates/gorca-core/src/commands/handlers.rs:74-80` — `announce` pushes a `Speak` effect with `survives_focus_change = true`
- `crates/gorca-core/src/commands/control.rs:4-5` — code comment: “no Control1 mutation makes the Reader speak (CTL-4)”
- `docs/adr/0011-settings-control-boundary.md:605-606` — CTL-4 defines the invariant
- `crates/gorca-daemon/src/control/wire.rs:1609-1638` — Control1 `Commands.Bind` triggers `ContentEdit::Keymap`; dictionary/symbol Put/Delete/Import routes are equivalent

**Concrete failure scenario:**
1. User adds a key binding via Control1 `Commands.Bind`, or adds a dictionary/symbol rule via the settings GUI (Control1 `Dictionaries.PutRule` / `Symbols.PutRule`).
2. `finish_content` writes the file and forces a `LoadCause::FileChanged` reload before replying.
3. The reload emits `Loaded(FileChanged)`; the Reader announces “settings reloaded” (or “settings reloaded, N problems”) with `survives_focus_change`, interrupting current speech even though the user is typing in the settings app. This is the extra confirmation CTL-4 forbids.
4. The existing `control_reload` suppression only covers explicit reload; no test asserts zero `Speak` effects for Control1 content edits.

**Suggested fix:** add a silent reload cause for control-originated content writes (or suppress the announcement when the reload is the forced self-write), while keeping external watcher changes announced. Add a Reader/config-task test that performs `Commands.Bind` and `Dictionaries.PutRule` through Control1 and asserts the reply completes without any `ReaderEffect::Speak` (and that a subsequent external file edit still announces).

---

## Should-fix findings

### SF-1 — Chooser navigation can be silently dropped while a page request is in flight

**Location:** `crates/gorca-core/src/chooser/engine.rs:319-341` (`navigate`), `:772-825` (`apply_ready`).
**Scenario:** Page 0 is loaded (max known 63). User presses PageDown (requests page 64, sets `deferred_target=64`) and then Last (`target=2499`, deferred overwritten, no request because `pending.is_some()`). Page 64 arrives: `on_current == false`, `deferred_target` 2499 is greater than the newly known max 127, so `apply_ready` returns without requesting the deferred page. The Last key press is lost and the chooser sits on page 0 until another key. Two PageDown presses while page 64 is pending also move only one page (both compute target 64 from the unmoved cursor). The engine comment says movement is coalesced (`:283-285`) but it only coalesces within already-known pages.
**Fix:** when a pending reply leaves `deferred_target` beyond `max_known` (both current and non-current branches), issue a request for the deferred page after clearing `pending`, or compute the deferred target relative to an in-flight move; add regression tests for `PageDown` + `Last` and `PageDown`×2 while loading.

### SF-2 — Modal stall alert can fire ~50 ms after a fresh key when the previous ack was late

**Location:** `crates/gorca-input-api/src/lane.rs:337-357` (`stall_since` set only when a key arrives and the previous ack is already visible), `:753-799` (`next_deadline`/`tick` use `stall_since + MODE_STALL`), `crates/gorca-input-api/src/keymap.rs:316-318`, `crates/gorca-core/src/commands/keys.rs:21`, `crates/gorca-daemon/src/input.rs:48-56`, `:100-104`, `:157-175`.
**Scenario:** In a modal mode, key 1 is sent at t=0. Key 2 is sent at t=950 ms while the Reader has not yet acked key 1; `stall_since` remains 0 and `sent=2`. At t=1000 ms the pump’s armed deadline fires; `ack` is still 1 (key 1 acked at 990 ms, or not yet), `ack < sent`, and `tick` sees `now - stall_since == 1000 ms >= MODE_STALL`; it raises `ModeStall`, sends a safe Focus grab and aborts the chooser/prompt — even though the Reader was alive 10–50 ms earlier and key 2 is only 50 ms old. The pre-ack reset added for the previous bug is only evaluated on the next key or on a tick after ack, not when ack advances without a new key.
**Fix:** track the last observed ack (or a per-key/in-flight timestamp ring) so that when `ack` advances, the stall reference becomes the send time of the oldest still-unacked key (or `max(stall_since, last_key_at)` when all but the last key are acked). Add a fake-clock unit test for the late-ack + near-deadline key case.

### SF-3 — Control1 fd read and dictionary rule read leak blocking tasks and silently return empty on timeout

**Location:** `crates/gorca-daemon/src/control/wire.rs:791-813` (`read_fd_bytes`), `:733-789` (`read_file_rules`); dispatch `crates/gorca-daemon/src/control/mod.rs:426-466`.
**Scenario A:** A same-UID client calls `Dictionaries.Import`/`Symbols.Import` with a pipe read end whose write end stays open and never writes. `spawn_blocking` runs `File::take(...).read_to_end(...)` and blocks forever. `tokio::time::timeout(2 s, job).await` drops the `JoinHandle`; it does not cancel the blocking task, so the thread and the `OwnedFd` leak. Repeated calls (rate-limited, but still tens per second) accumulate blocking threads and fds; eventually tokio’s blocking pool is saturated and subsequent config/content work that needs `spawn_blocking` stalls, while Control1 calls hit their deadlines. The ADR lists bounded fd read and no blocking, but dropping the handle is not cancellation.
**Scenario B:** `read_file_rules` runs a blocking read/parse with a 250 ms timeout and maps both timeout and errors through `.ok().and_then(Result::ok).unwrap_or_default()` to an empty rule list (`:778-782`). A slow dictionary (or a file replaced by a blocking object) makes the settings GUI show 0 rules with no diagnostic, while the blocking read continues in the background.
**Fix:** make fd reads deadline-aware and cancelable (nonblocking/poll with a deadline, or read in bounded chunks with cancellation, or a bounded blocking-pool permit and explicit refusal when full); return a timeout/`io` diagnostic from `read_file_rules` rather than an empty successful page. Add a test with a never-ready pipe and a slow reader asserting the thread/fd is reclaimed and an error is returned.

### SF-4 — `Speech.Voices` ignores its `lang` argument; `Dictionaries.Preview` ignores its `app` argument

**Location:** `crates/gorca-daemon/src/control/wire.rs:1437-1452` (`let _ = lang;`), `crates/gorca-daemon/src/control/mod.rs:898-944` (`speech_voices` always queries `effective.settings.speech.language`), `wire.rs:815-858` (`preview_transform`, `:839-844` dead `let _ = eff;`). ADR-0011:337, :358.
**Scenario:** The settings voice chooser requests `Voices("ru", 0, 50)` while the configured speech language is `en`; the backend inventory is queried for `en`, and configured voices are returned without language filtering. Users cannot list voices for the language they are about to select, and the cache key is wrong. `Dictionaries.Preview(text, lang, "firefox")` previews with the global dictionary scope instead of the active profile/extension/dictionary layers for `firefox`, so the GUI preview does not match application speech. Both are explicit ADR signatures/states.
**Fix:** pass `lang` into `speech_voices`; when empty fall back to the configured language, query the backend inventory per requested language, and keep/page the results per language. Pass `app` into the preview scope resolution (profile/extension layers for that app, empty = global) and test the scoped output. Remove the dead `eff` block.

### SF-5 — SN-6 per-owner 64-container bound is per parent and manifest groups bypass it; depth is per parent only

**Location:** `crates/gorca-core/src/plugin_port.rs:1711-1716` (`owner_count` counts only `accepted` on the current parent), `:3079` (`manifest_groups` is a fixed per-plugin count), `:3151-3171` (guest admission compares `manifest_groups + guest_total + kept.len()` for one parent), `crates/gorca-core/src/doc_actor/translate.rs:1861-1878` (depth only among siblings on the same parent), `:1950-1953` (only the global 256 synthetic-node budget is enforced writer-side); ADR-0029:118-119.
**Scenario:** A first-party or T2 plugin with 10 manifest `[[vgroup]]` entries matches 10 different parents. `groups_for` accepts up to 64 containers for the owner on each parent, and the admission check counts the same 10 manifest entries on every parent without subtracting containers already built on other parents; the writer only enforces the document-wide 256 total. One owner target can therefore own up to 256 containers in a scope (>64), and `Limit` is not counted as required. The writer keeps existing containers first, so the per-owner bound does not constrain growth deterministically. Separately, the depth check only counts containers whose spans nest on the same observed parent; a synthetic container inside a parent that is itself nested inside another synthetic container (via DOM nesting) can exceed depth 2 across parents. If SN-6’s “per scope” means per document/scope and “nesting depth” means total synthetic ancestry, both need enforcement at resolution/admission or writer level.
**Fix:** count accepted containers per `(owner, scope)` across all parents (for manifest and guest groups) and reject/refuse with the `Limit` statistic at 64; make the writer enforce or account per-owner limits too. Clarify the scope of the depth bound and, if total ancestry is intended, compute synthetic ancestor depth in `validate`/`groups_for`; add multi-parent manifest and nested-DOM tests.

### SF-6 — `ListSource` cold filter with no listener returns `Pending` forever; S-6 report claims synchronous handling

**Location:** `crates/gorca-core/src/chooser/sources/mod.rs:365-384` (`page` only calls `submit` when `out.listener.is_some()`, but returns `PageResult::Pending` unconditionally); `docs/reports/2026-12-20-lpe-m15a-s6-fixes.md:49-50` claims “Jobs with no listener are handled synchronously (unit-test/plain callers), preserving old behavior.”
**Scenario:** A caller without a listener (unit-test/plain source caller, or a future engine path that constructs `ChooserOut` without a listener) calls `page` on a cold large list with a non-empty filter. No job is submitted, the worker never runs, and the call remains pending forever. Production Reader paths pass a listener today, so the impact is a broken API path and a false verification claim rather than a live hang; tests only use the small-list fast path for the no-listener case (`:53-55`).
**Fix:** when `out.listener.is_none()`, either compute the filtered page synchronously (old behavior) or return an explicit error/`Ready` fallback instead of `Pending`; update the report and add a cold large-list no-listener test.

### SF-7 — Extension chooser port robustness: ignored timer spawn failure, arbitrary app slot, silent action drop, notice broadcast/skip

**Location:** `crates/gorca-ext-host/src/chooser.rs:263-290` (`std::thread::Builder::new().spawn(...)` result discarded; one OS thread per page request on the Reader call path), `:423-435` (`find_slot` returns the first `apps.values()` active slot, HashMap order), `:471-480` (`act` drops `try_send` failures silently), `crates/gorca-ext-host/src/host.rs:840-852` (notice hook invoked on every slot with CHOOSER; busy slot skips; error ignored), `host.rs:591-620` (throwaway instance and `list_sources` at startup).
**Scenario:** If timer-thread creation fails (RLIMIT_NPROC/thread limit), an extension that never answers a page leaves the chooser Pending until Escape/5-minute idle. For an extension attached to multiple app instances, page/act requests go to an arbitrary instance depending on `HashMap` iteration, so results can differ from the app the user is in; `act` queue-full/no-slot failures produce no feedback and the action disappears. A notice arriving while the slot is busy is dropped, so the notification ring can miss a banner (the code comment acknowledges this). The thread-per-request allocation on the Reader and startup instantiation should not be on the Reader path.
**Fix:** use a timer task or at minimum treat timer spawn failure as an immediate `Timeout` reply; route requests to the deterministic app slot (or register per-app sources); make `act` surface `Unavailable`/queue-full through the chooser effect or a diagnostic; decide whether notice loss under busy is acceptable and document/test it; use a worker/timer facility instead of spawning an OS thread per page request.

### SF-8 — `report.synthetic_structure_toggle` changes the stored setting only; synthetic containers do not toggle until restart

**Location:** `crates/gorca-core/src/commands/handlers.rs:375-387` (handles toggle by `apply_change(Change::SyntheticStructure(v))`, republishes, announces on/off), `crates/gorca-daemon/src/lib.rs:730-732` (gate `settings.synthetic && synthetic_structure` read once at startup), `crates/gorca-daemon/src/config_task.rs:767-777` (`startup_plugins` reads once), `crates/gorca-core/src/doc_actor/fuse.rs:347-349` (`set_structure_enabled` only per open scope). No consumer filters synthetic nodes on the live `report.synthetic_structure` value.
**Scenario:** A user with synthetic containers visible runs the `report.synthetic_structure_toggle` command (or changes the setting and saves). Gorca announces “add-on structure containers off” but existing documents keep the containers, and new documents keep building them (the bridge’s `structure_enabled` was set at startup), until daemon restart. Turning it on likewise does nothing until restart. The wasm report admits the runtime toggle and dissolve-all are not wired (`docs/reports/2026-12-20-wasm-engineer-adr0029-synthetic-nodes.md:89-91`), but the command/help text (`crates/gorca-i18n/catalog/en/commands.msg:280`, settings help `:125-126`) does not say restart is required.
**Fix:** wire the effective report change to the plugin service/bridge and force a structure rebuild/dissolve on toggle (or, as a short-term contract fix, make both the command and settings help say “takes effect after restart”, and add a test that the setting is stored for next start). Keep the admitted gaps in the report.

### SF-9 — `Extensions.List` runs synchronous filesystem scanning on the Control1 async task

**Location:** `crates/gorca-daemon/src/control/mod.rs:1016-1018` calls `gorca_plugin_host::admin::listed_plugins(env)`, which reads package state from disk (`crates/gorca-plugin-host/src/admin.rs:364`); dispatch `control/mod.rs:426-466` wraps the handler in a timeout but the blocking call is not cancelled.
**Scenario:** On a cold or slow filesystem, `Extensions.List` blocks a tokio worker for the scan; the Control1 timeout can return while the worker remains blocked, and competing Control1 requests on the same runtime may queue behind it. The product rule is no blocking work on the control/reader path without deadline-aware offloading.
**Fix:** move `listed_plugins` to `spawn_blocking` with an explicit deadline/error, or cache the plugin listing and refresh it on the plugin runtime’s change notifications; return a deterministic diagnostic if the scan cannot finish in time.

### SF-10 — WIT 0.5/ADR/docs coherence and report-claim corrections

**Location:** `docs/adr/0034-chooser-prompt-modes-lists-find-copy.md:14`, `:19-20` says “WIT: none … the next WIT bump (M18) adds the export”; `docs/decisions.md` (2026-10-25 row referenced at `docs/adr/0026-wasm-plugin-model.md:1040`) still describes `gorca:ext@0.4.0` as frozen; the 2026-12-20 decisions row records the 0.5.0 bump without amending ADR-0034/ADR-0026. `wit/gorca-ext-0.11/structure.wit:4-7` still says `group`/`ungroup` are “linked and dropped with the count `unsupported` until slice SN-1 lands” although SN-1 landed; `docs/adr/0029-synthetic-nodes.md:154` says default true while `:245` and the code say default OFF; `docs/adr/0011-settings-control-boundary.md:577` vs ADR-0013 “default config” is the safe-mode contradiction in MF-2. The S-4 report’s WASM row (`docs/reports/2026-12-20-rust-engineer-m15a-s4.md:80-81`) and the S-6 no-listener claim (`...lpe-m15a-s6-fixes.md:49-50`) should be corrected; the S-6 acceptance artifact is against `dc8b628d` + overlay, not `b075f934`.
**Scenario:** A future implementer following ADR-0034/ADR-0026 would reject or re-add the chooser WIT export thinking it is M18 work; an implementer following ADR-0029 §5 would default `report.synthetic_structure` on, contradicting QS-2 and the shipped default; an extensions developer might trust the WASM result and ship a component whose titles are raw references. The WIT 0.11 package version itself is coherent (0.11.0 unchanged; no bump was needed in this commit); the defect is documentation/stale status, plus the incorrect verification claims already detailed in MF-2/MF-3/SF-6.
**Fix:** amend ADR-0034 (WIT 0.5 export is now shipped; update §2.9 and status) and the decision row, mark the old 0.4.0 freeze as superseded, fix the ADR-0029 default lines, remove the stale WIT 0.11 header sentence, and add a report-correction note to the S-4/S-6 reports (or a follow-up report) recording the actual evidence. Re-run the WASM path and the final-commit S-6 suite when the fixes land.

---

## Nits

### N-1 — `looks_like_relative_time` matches substrings, including bare `"now"`; notification folding skips NFC

**Location:** `extensions/ext-gnome-shell/src/notifications.rs:147-168` (`l.contains("now")`, etc.), `:423-430` (`fold` lowercases and maps `ё`, no NFC; core fold does NFC, `crates/gorca-core/src/chooser/fold.rs:5-32`).
**Scenario:** A banner label `["app", "Now playing", "Title", "Body"]` is treated as `[app, time, title, body]` because `"Now playing"` contains `"now"`: the title becomes `"Body"` or the body shifts, losing/mislabeling banner text. A precomposed/decomposed mismatch in filter text (`й` vs `и + combining breve`) can also fail to match the core’s folded filter.
**Fix:** match whole relative-time tokens (or anchored/punctuated patterns) instead of `contains("now")`; use the shared NFC + case fold (or reuse the core’s fold) in the extension.

### N-2 — `ChooserSummary.no_matches` is true while the chooser is still Opening/Loading/Filtering

**Location:** `crates/gorca-core/src/chooser/engine.rs:257-268` (`no_matches: self.phase != Closed && self.current_item().is_none()`).
**Scenario:** User opens an extension source (always asynchronous) or a >2000-item source and immediately runs `info.where_am_i` (or the chooser is querying): the chooser has no item yet because the page is pending, and the summary says “no matches” rather than “loading”. After the page arrives it becomes fine.
**Fix:** report `no_matches` only when the phase is ready and the list is known empty (e.g. `Ready && current_item.is_none()`), and let `where_am_i` say “loading” while a request is pending; add a unit test.

### N-3 — Prompt abort uses chooser-side “list” wording for a Find prompt

**Location:** `crates/gorca-core/src/chooser/reader.rs:647-658` uses `M::ChooserClosedSurfaceGone` for both Chooser and Prompt; `crates/gorca-i18n/catalog/en/system.msg:256` says “closed: the list is no longer available”; `ru:253` says “закрыто: список больше недоступен”.
**Scenario:** A Find prompt whose surface disappears announces “the list is no longer available” even though the user is in a Find prompt, not a list.
**Fix:** add prompt-specific abort strings (or neutralize to “the prompt is no longer available”) and use them when the aborted mode is `Mode::Prompt`.

### N-4 — Viewer `event_line` can exceed `LINE_MAX` when the utterance language is very long

**Location:** `crates/gorca-daemon/src/control/viewer.rs:292-333` (`prefix_len` includes the untruncated escaped `lang`; `budget = LINE_MAX.saturating_sub(prefix_len + suffix_trunc.len() + 1)`).
**Scenario:** `speech.language` is not length-bounded by config validation (`crates/gorca-config/src/settings.rs:732` is a plain `String`; Control1 checks `MAX_LANG_BYTES` only on request args). A configured language string longer than ~8 KiB makes `budget` zero and the serialized line longer than `LINE_MAX`, contradicting the function comment/tests; a moderately long language also truncates all utterance text to nothing.
**Fix:** cap the language representation inside the line (or return an explicit error for an invalid configured language) and compute the budget from the actual prefix after a bounded escape; add a test with a very long language.

### N-5 — `Commands.Bind` accepts unknown command names as success

**Location:** `crates/gorca-daemon/src/control/wire.rs:1581-1587` calls `ctl::plan_keymap_bind("", ...)`; `crates/gorca-config/src/control.rs:1285-1302` validates only identifier characters/length, not that `cmd` exists in the command table; unknown commands surface later as `DiagMsg::UnknownCommand` during compile (`crates/gorca-core/src/commands/compile.rs:253`).
**Scenario:** A GUI bug or CLI user binds `"gorca+ctrl+k"` to `"speech.stpo"`. Control1 returns empty diagnostics (success) and writes the file; the reload then reports an unknown-command problem (and, with MF-4, may speak it). The GUI has no immediate error tied to the Bind call.
**Fix:** validate `cmd` against the command table (or the effective command resolver for the context) before writing and return `parse`/`unknown-command` diagnostics; add a negative Bind test.

---

## Honesty / evidence audit

1. **S-4 WASM 5/5** (`docs/reports/2026-12-20-rust-engineer-m15a-s4.md:74,80-81,103-105`): not supported by the current code path; current extension titles are raw encoded references (MF-3), which would fail `shell_notifications.py:245-248` unless the test fell back to native `ShellPolicy`. No preserved S-4 run logs were found; `s4_chooser.rs` does not assert titles. Treat the WASM row as unverified until re-run and preserved.
2. **Safe-mode global repairs** (`...lpe-m14-s3457.md:25-26`): false in the real daemon (MF-2); the unit test only exercises the fake reader and never calls `save_profiles`.
3. **S-6 no-listener synchronous handling** (`...lpe-m15a-s6-fixes.md:49-50`): false; `page` returns `Pending` without submitting when `out.listener.is_none()` (SF-6).
4. **S-6 final artifact**: `attempt-20261219-181229-2619449` was produced at `dc8b628d` + overlay, not `b075f934`; two overlay files (`chooser/reader.rs`, `commands/tests/chooser_prompt.rs`) differ from the final tree. The final tree passes my core (1403) and daemon (184 with `ulimit -r 0`) tests, but a preserved S-6 matrix on the final commit is missing.
5. **Daemon test topology failure**: the first `gorca-daemon --lib` run failed exactly at `topology.rs:1151` (`fifo:15` vs `none`) and passed 184/184 with `ulimit -r 0`; this is the known host RT-limit environment dependency, not a code defect, but a plain `cargo test` in this environment will fail it unless the harness sets `ulimit -r 0`.
6. **Gate cleanup**: no weakened rules found; `s6.rs` is test-only, envrule exemption scoped to it, strings allowances align with test/internal data, and `xtask deps`/fmt/clippy are clean. The only residual is the whole-file string allowance for a large test module (acceptable while it remains `#[cfg(test)]`).

## Remaining gaps / not verified (not counted as findings)

- I did not rerun the full private headless Shell e2e suites (`tests/settings/e2e_control1_gui.py`, `shell_notifications.py`, `tests/shell/run_shell.sh`) or the S-4 WASM component run; those claims remain based on the implementers’ reports, with the evidence caveats above.
- `gorca-ext-host` library/integration tests were not rerun because the link step failed on a full `/tmp` tmpfs (environment; target cleaned). The static review and the S-6 preserved `ext-host-chooser-port.log`/`support-ext-host-chooser-unit.log` cover the reviewed code.
- Known M15-scope gaps are honestly noted by the reports and remain open: chooser `CopyText` speaks a placeholder/does not yet copy until the M15 clipboard path; speech-history list actions and find/elements features are phased; synthetic `explain` attribution, runtime toggle/dissolve-all, a rebuilt guest-WASM group fixture, SM metrics and SN-TG1 fixture are not present; installed `ext-vte` 0.4.0 still needs rebuilding for 0.5.0.
- No FUSE/fact-api redesign was introduced in this commit; PresIr `ListEntry` field kinds are unchanged (`crates/gorca-core/src/chooser/present.rs`); WIT 0.11 package version is coherent (header stale only).
- No live-session safety violation occurred; all D-Bus checks ran under `tools/private-session.sh` and the Control1 tests’ own private `dbus-daemon`.
