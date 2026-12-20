# M16 terminal corpus: product gap fixes (ext-vte)

Date: 2026-12-19. Author: linux-platform-engineer. Scope: the eight product gaps in
`docs/reports/2026-12-19-test-engineer-m16-terminal-corpus.md` (fish/zsh/bash real-VTE corpus).
No commit was made. No live desktop, live session bus, a11y bus, compositor or Orca process was
touched: the real-VTE corpus ran inside `tools/private-session.sh` (which wraps the existing
`tests/term/run_real_vte.sh` private compositor/AT-SPI stack), and the replay/fuzz tests are
pure state-machine tests. Build artifacts lived under `/tmp/lpe-m16-target` and were removed.

## Result summary

Before = the M16 corpus report (fixtures/replay tests as handed over); after = this block.

| Surface | Before | After |
|---|---|---|
| Real-VTE corpus (`tests/term/run_m16.sh`, 15 scenarios, 94 VTE ground-truth checks) | 15/15 PASS, 0 FAIL (`/tmp/m16-runs/full1`) | 15/15 PASS, 0 FAIL, 94/94 checks (`/tmp/lpe-m16-runs/after1`) |
| M16 replay policy tests (`cargo test -p ext-vte --test m16_replay`) | 16 passed, 8 gap tests `#[ignore]` (all 8 failed when forced), 1 diagnostic ignored | 24 passed, 0 failed, 1 diagnostic ignored (8 gaps un-ignored) |
| ext-vte unit tests | 107 passed | 112 passed |
| ext-vte fuzz invariant (40 seeds, typed echo only) | passed | passed |
| Real-VTE `replay.rs` (2 recordings) | 2 passed | 2 passed |

## Per-gap before/after

| # | Gap | Before (replay) | Fix (path:line) | After (replay) |
|---|---|---|---|---|
| 1 | Fish autosuggestion ghost spoken as typed text | `type e` -> `["e","cho"]` | `session.rs:1331` `line_edit`: residual inserted text beginning at/after the caret on the cursor row is suggestion text, not echo; ghost deletion after the old caret is not spoken | `type e` -> `["e"]`, `type ho` -> `["h","o"]`, `space hi` -> `[" ","h","i"]` |
| 2 | Menu/pager Down/Up speaks the whole command line | zsh/fish Down -> `["ls /usr/bin/base32"]` | `session.rs:1735` `list_below` (candidate rows below the cursor row), `recalled`/`line_edit` speak `word_at(line, caret-1)` | zsh/fish Down -> `["/usr/bin/base32"]` |
| 3 | Multiline recall concatenates rows / keeps fish 43-space indent | zsh `["echo \"foobar\""]`, fish `["echo \"foo` + 43 spaces + `bar\""]` | `session.rs:559` `command_at`: screen rows are hard lines (VTE joins soft-wrapped cells without a newline; verified live), join with `\n`; strip a fish continuation indent equal to the prompt width | zsh `["echo \"foo\nbar\""]`, fish `["echo \"foo\nbar\""]` |
| 4 | Ctrl+R accept/rerun output silent, search UI noisy | accept -> `["u@h %","u@h %"]`; zsh query repeats `bck-i-search: tw_`; fish repeats the whole UI | `session.rs:1260` `consume_search_query` explains query keys in the search prompt; `search_only` skips redrawn search UI; candidate rows are not spoken; accepted output is read | accept -> `["two\nu@h %","u@h %"]`; query typing -> `["t","w","o"]` (zsh) / `["f","o","o"]` (fish) |
| 5 | Right prompt (`[12:34]`, `[R]`) spoken in prompt-line utterances | enter -> `"hi\nprompt ... [12:34]"` | `session.rs:635` `trim_prompt_right`, used by `analyze` output lines and `say_line` when the cursor row is a prompt line; `command_at` already cuts at the caret for recall | enter -> prompt line without `[12:34]` / `[R]` |
| 6a | oh-my-zsh `➜ ` missing from default prompt markers | Up -> `["zsh-ohmy-pro ➜ echo hi"]` | added `"➜ "` (U+279C) to default `prompt_markers` in `gorca-ext-api` (`terminal.rs:329`), `gorca-config` (`settings.rs:1187`), `docs/config-reference.md`, `docs/plan/checklists/M6.md` | Up -> `["echo hi"]` |
| 6b | zsh without `COMBINING_CHARS` reads `<0301>` | `type combining` adds `"<0301>"`; Left -> `["<"]` | `session.rs:1741` `placeholder_at`: a `<XXXX>` echo of a pending typed character is silent; `say_at` Char on a placeholder reads its base character | `type combining` -> `["e","\u{301}"]`; Left -> `["e"]` |

## Implementation notes

- `extensions/ext-vte/src/session.rs`
  - `command_at` (`:559`): tries the untrimmed known prompt prefix (keeping the prompt's trailing
    blank) before the trimmed form, joins continuation rows with `\n`, strips the fish
    prompt-width indent, and cuts the cursor row at the caret (right prompt).
  - `trim_prompt_right` (`:635`): cuts a prompt-line utterance at the caret when the remaining
    suffix is padded (a right prompt); used in `say_line` (`:1604`) and the output path of
    `analyze`.
  - `consume_search_query` (`:1260`) + `is_search_prompt`/`is_search_candidate`/`screen_has_search`
    (`:1759`): incremental-search query chars update the prompt, hence they explain the pending
    typed keys; search-prompt/candidate rows are UI, not output. Only a redraw of an already
    visible search UI is suppressed; opening the search still speaks its prompt once.
  - `recalled` (`:1305`) and `line_edit` (`:1331`): candidate menus/pagers below the cursor row
    make Down/Up a selection (word at the caret) instead of a history recall; autosuggestion
    ghost detection and combining-placeholder echo.
  - `say_at` (`:1553`): Left across a zsh `<XXXX>` combining placeholder reads the base scalar.
- `extensions/ext-vte/src/session/tests.rs`: five new unit regressions (ghost after caret,
  multiline rows + fish indent, completion candidate, right prompt on focus, combining
  placeholder); the wrapped-command recall test normalizes the new row separator
  (`\n`, since VTE emits soft wraps as one logical row).
- `extensions/ext-vte/src/prompt.rs`: default-marker assertions for `➜ `.
- `extensions/ext-vte/tests/m16_replay.rs`: the 8 gap tests are un-ignored; the flow tests that
  encoded the old gap behaviour now assert the fixed behaviour (candidate-only Down, no right
  prompt, no repeated search UI). Only `dump_fixtures` stays `#[ignore]`. The existing M16
  replay tests were untracked files from the corpus block, so adjusting those six flow
  assertions does not change any committed test contract.
- `tests/term/README.md`: notes the gap tests are active regression tests.
- Shared default lists updated (`crates/gorca-ext-api/src/terminal.rs`,
  `crates/gorca-config/src/settings.rs`, `docs/config-reference.md`,
  `docs/plan/checklists/M6.md`); no contract/WIT change.

## Verification

Gate run after the fixes (logs `/tmp/lpe-{fmt,clippy,buildext,wstest,related-tests}.log`):

| Gate | Result | Detail |
|---|---|---|
| `rustfmt --edition 2024 --check` on the owned files (`ext-vte` src/tests, `gorca-ext-api/src/terminal.rs`, `gorca-config/src/settings.rs`) | PASS | clean |
| `cargo fmt --all -- --check` | BLOCKED (not ours) | 95 `Diff in` blocks in other agents' in-flight files (gorca-config/lib.rs, patch.rs, gorca-connector-atspi tests, gorca-core, ...); none in the owned files |
| `cargo clippy -p ext-vte -p gorca-ext-api --all-targets -- -D warnings` | PASS | finished clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | FAIL (not ours) | `crates/gorca-present/src/compose.rs:39` `verbose_bit_mask`; `crates/gorca-speech/src/symbols.rs:838` `return_self_not_must_use` |
| `cargo test -p ext-vte` (lib + fuzz + m16_replay + replay) | PASS | 112 lib, 1 fuzz (40 seeds), 24 m16 (1 diagnostic ignored), 2 replay |
| `cargo test -p gorca-ext-api` | PASS | 5 passed, 1 doctest ignored |
| `cargo test --workspace` | BLOCKED (not ours) | `gorca-core` does not compile in the shared tree: `crates/gorca-core/src/commands/handlers.rs:372,375` `vactions_menu_open`/`vactions_primary` methods not found (in-flight edit) |
| `cargo test -p gorca-config` | BLOCKED (not ours) | `crates/gorca-config/src/patch.rs:742` `Overlay` initializer missing fields (in-flight edit) |
| `xtask deps` / `xtask strings` | FAIL (not ours) | PR-7 strings in other agents' files: `gorca-core/src/doc_actor/translate.rs:717`, `gorca-daemon/src/config_task.rs:840`, `gorca-daemon/src/input_file.rs:125,190,206`; dep/env/entry/legacy/host/secret rules themselves ok |
| `xtask legacy` | PASS | no legacy API |
| `xtask build-ext` | PASS | `ext-vte` and `ext-gnome-shell` `wasm32-wasip2` components built |

No code outside the fix was changed to make the concurrent failures pass; they are reported as-is.

Real-VTE corpus after: `tools/private-session.sh -- bash -c 'cd <repo> && tests/term/run_m16.sh --out /tmp/lpe-m16-runs/after1'`.
Recordings kept in `/tmp/lpe-m16-runs/after1` (`summary.json`, per-scenario `.jsonl`/`.log`).

Focused tests:

```sh
. ./env.sh
export CARGO_TARGET_DIR=/tmp/lpe-m16-target CARGO_INCREMENTAL=0
cargo test -p ext-vte --test m16_replay      # 24 passed, 1 ignored (diagnostic)
cargo test -p ext-vte --lib                  # 112 passed
cargo test -p ext-vte --test fuzz            # 40 seeds passed
cargo test -p ext-vte --test replay          # 2 passed
```

## Remaining gaps / risks

- Fish omits an attached combining mark from `GetText` while it is being typed (environment/VTE
  quirk; unchanged). Zsh without `COMBINING_CHARS` is handled for the typed echo and caret
  read; pasted or late-arriving placeholders (no pending key) could still be spoken.
- Soft-wrapped cells are assumed to arrive without a row break (verified on real VTE 0.80.1
  with a 117-character bash line on a 100-column window). A terminal bridge that splits soft
  wraps into rows will make recalled commands carry `\n` at the visual row boundary.
- A continuation row whose leading blanks equal the prompt width is treated as fish's
  rendering indent (including a hard-newline command that genuinely starts with that many
  spaces).
- Multi-line fish autosuggestions (ghost spanning rows) are not classified as ghost text; the
  current rule only ignores ghost text on the cursor row.
- Search UI recognition is lexical (`bck-i-search:`/`fwd-i-search:`/`i-search:`/`search: ` and
  fish `►` rows); a shell with a translated or customised search prompt falls back to the old
  behaviour (no suppression, still correct output).
- The V4 daemon review e2e with wide characters and the remaining M16 TUI items (`tmux`/`screen`/
  `vim`/`htop`/`mc`, OSC 133 prompt marks) remain for the next block, as in the corpus report.
