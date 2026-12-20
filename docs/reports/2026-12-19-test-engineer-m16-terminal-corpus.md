# M16 terminal corpus: zsh, fish, wide characters and terminal edge cases

Date: 2026-12-19
Agent: test-engineer
Scope: M16 (terminal completeness), first block: corpus and harness for zsh, fish, bash, wide
characters and the M6 follow-ups. Owner decision 2026-12-19: the 8 h soak (V5) is **not** required
for this block and was not run.

## Deliverables

| Path | What it is |
|---|---|
| `tests/term/m16_rd.py` | Mutter RemoteDesktop helper for the private compositor (`click`, `key`, `keysym`, `keydown`/`keyup`); refuses to run outside the private bus |
| `tests/term/m16_vte.py` | shared real-VTE driver: hermetic workdir/HOME/ZDOTDIR/XDG_CONFIG_HOME, starts bash/zsh/fish in `gnome-terminal-server`, records `snapshot`/`marker`/`key`/`text-changed`/`caret`/`state`/`selection` JSONL; `Ctrl+Shift+U` for non-ASCII scalars |
| `tests/term/m16_scenarios.py` | 15 scenarios with VTE ground-truth checks |
| `tests/term/m16_probe.py` | runs scenarios in a private session, never overwrites a recording, writes `summary.json` and a PASS/FAIL table |
| `tests/term/run_m16.sh` | sources `env.sh` and runs the probe under `tests/term/run_real_vte.sh` (private compositor + isolated AT-SPI world) |
| `tests/term/README.md` | M16 usage, file table, input limits and gap-test conventions |
| `extensions/ext-vte/tests/fixtures/m16/*.jsonl` | 15 real-VTE recordings replayed by the policy tests |
| `extensions/ext-vte/tests/support/m16_replay.rs` | replay driver (rebuilds the screen, checks every snapshot, answers screen reads, records speech) |
| `extensions/ext-vte/tests/m16_replay.rs` | 16 passing tests (each through raw and T-1 collapsed delivery) + 8 `#[ignore]` gap tests + 1 diagnostic |
| `extensions/ext-vte/tests/fixtures/m16/` + `run_m16.sh` | reproduce any recording: `tests/term/run_m16.sh --out /tmp/m16-runs/<run> --only <id>` |

Small product fix (in `ext-vte`, disjoint from other block work):
`extensions/ext-vte/src/session.rs:587-600` and `:1216-1221`: `command_at` now ends the command at
the caret column, so a right prompt padded to the right edge (zsh `RPROMPT`, fish right prompt) is
no longer part of history recall. Regression test:
`extensions/ext-vte/src/session/tests.rs::right_prompt_text_is_not_part_of_the_recalled_command`.

System change: `sudo apt-get install -y --no-install-recommends zsh fish zsh-autosuggestions`
(installed zsh 5.9-8+b25, fish 4.0.2-1, zsh-autosuggestions 0.7.1-1; log `/tmp/m16-apt.log`). Not
installed: `tmux` (absent); `screen`, `vim` already present; `htop`/`mc` absent.

## Real-VTE corpus results

Command: `tests/term/run_m16.sh --out /tmp/m16-runs/full1` (private session, real
`gnome-terminal-server` 3.56.2 / libvte 0.80.1). Total scenario time 171.0 s (script ~2 min 54 s).
Result: **15/15 PASS, 0 FAIL**, 94 ground-truth checks. Recordings kept in `/tmp/m16-runs/full1`
(`zsh-default-prompt.jsonl` in the fixture set is the re-recording in `/tmp/m16-runs/refix1` after a
marker-order fix in the scenario; its VTE checks also pass). Fixtures match the kept recordings
byte for byte.

| Scenario | Shell / setup | What it drives | VTE checks | Probe | Replay |
|---|---|---|---|---:|---|
| `bash-wide` | bash | type CJK, emoji, combining, RTL; Left/Home/End; Backspace/Delete; Enter | 9 | PASS | PASS |
| `zsh-default-prompt` | zsh default | type, Enter, Up/Down, bare `%` marker | 4 | PASS | PASS |
| `zsh-prompt-right` | zsh colored + `RPROMPT '[12:34]'` | type, Enter, Up, edit, Backspace, Ctrl+U | 4 | PASS | PASS |
| `zsh-ohmy-prompt` | zsh `➜ ` arrow prompt | type, Enter, Up, edit, Backspace | 3 | PASS | PASS (typing), gap (Up) |
| `zsh-line-edit` | zsh + compinit + key bindings | Home/End/Left/Right, Ctrl+A/E, Alt+B/F, Ctrl+Left/Right, Ctrl+W/K/U, Tab, Backspace, Enter | 12 | PASS | PASS |
| `zsh-completion` | zsh menu-select | Tab list, Tab select, Down x2, Enter accept, Ctrl+C | 6 | PASS | PASS (flow), gap (Down) |
| `zsh-history-multiline` | zsh | Up/Down, Ctrl+R search, `"` and `\` continuation, Ctrl+C, multiline recall | 9 | PASS | PASS (flow), gaps (recall, search accept) |
| `zsh-wide` | zsh `setopt combining_chars` | wide typing + motions + Backspace/Delete + Enter | 10 | PASS | PASS |
| `zsh-wide-default-combining` | zsh without `COMBINING_CHARS` | combining mark echo, Left, Backspace | 3 | PASS | gap (placeholder) |
| `zsh-wide-output` | zsh | printf output with combining, CJK, emoji, flag, ZWJ family, RTL | 6 | PASS | PASS |
| `fish-autosuggestion` | fish | type prefix/ghost text, Enter, Up/Down | 5 | PASS | PASS (flow), gap (ghost text) |
| `fish-completion` | fish autosuggestion off + pager | Tab pager, Tab select, Down, Esc, Enter | 5 | PASS | PASS (flow), gap (Down) |
| `fish-prompt-right` | fish `fish_right_prompt '[R]'` | type, Enter, Up | 2 | PASS | PASS |
| `fish-multiline-history` | fish | `"` continuation, recall, Ctrl+C, Ctrl+R + query + Esc, continuation Ctrl+C | 5 | PASS | PASS (flow), gap (recall indent) |
| `fish-wide` | fish autosuggestion off | wide typing + motions + Backspace/Delete + Enter | 11 | PASS | PASS |

Replay policy tests (`cargo test -p ext-vte --test m16_replay`): **16 passed, 0 failed, 9
ignored** (8 gaps + diagnostic). Every fixture is replayed twice (raw and T-1 collapsed); the
transcripts are identical and every recorded snapshot equals the rebuilt screen and caret. The 8
ignored tests fail today on purpose and assert the desired behaviour.

Wide-character facts confirmed on real VTE:
- VTE `GetText` offsets count Unicode scalars; rows end in `\n`; written trailing blanks are kept;
  soft-wrapped rows are joined without a newline.
- bash and zsh (`combining_chars`) include the combining mark in the line text; typed CJK, emoji,
  combining and RTL echo once per scalar in order, caret ground truth matches the shell cursor, and
  Left over the combining cluster reads the base `e` once.
- `zsh-wide-output` keeps `é`, `日本`, `😀`, `🇳🇱`, `👨‍👩‍👧` and `مرحبا` verbatim in one line.
  The policy speaks the output line unchanged; ext-vte review line source and core units operate
  on that same text (`TermUnits` uses grapheme clusters in core).

## Product gaps and observations

1. **Fish autosuggestion ghost text is spoken as typed text.** `fish-autosuggestion`: typing `e`
   says `["e", "cho"]`; typing `echo hi` says `"ome/"` after `h` and again after `i` as the
   suggestion is replaced. Ghost text lies on the cursor row after the caret and is treated as
   inserted text. Ignored test `fish_autosuggestion_is_not_spoken`. Suggested fix: in `ext-vte`,
   classify screen text inserted after the caret on the live prompt row as suggestion (and
   deletions of it) rather than typed echo/output.
2. **oh-my-zsh `➜ ` prompt is not a default marker.** `zsh-ohmy-prompt`: Enter reads the prompt
   `zsh-ohmy-pro ➜`, but Up recall says `zsh-ohmy-pro ➜ echo hi` because no default marker matches
   `➜ `. Setting `prompt_regex = "^.*?➜(?: |$)"` makes Up say `echo hi` (passing test
   `zsh_ohmy_prompt_history_recall_works_with_prompt_regex`). Ignored test
   `zsh_ohmy_prompt_history_recall_excludes_prompt_by_default`. Suggested fix: add `"➜ "` to the
   default `prompt_markers` (the bare-prompt fallback already trims the space), or document the
   regex in the config template.
3. **Menu/pager selection re-reads the whole command line.** zsh menu-select Down:
   `"ls /usr/bin/base32"`; fish pager Down: `"ls /usr/bin/base32"`; closing fish pager with Esc
   reads `"user.tester.name@debian /t/m/fish-complet> ls /usr/bin/b"`. Ignored tests
   `zsh_menu_select_speaks_only_the_candidate`, `fish_pager_speaks_only_the_candidate`. Suggested
   fix: when the cursor row changed only by menu selection and the candidate list is still on
   screen, speak the changed candidate/token instead of the full line.
4. **Multiline history recall joins rows without a separator / keeps indent.** zsh Up on a
   two-row command says `"echo \"foobar\""`; fish Up says `"echo \"foo` + 43 spaces + `bar\""`.
   Ignored tests `zsh_multiline_history_recall_keeps_lines_apart`,
   `fish_multiline_history_recall_does_not_keep_indent`. Suggested fix in `command_at`: join rows
   with `\n` (or a space) and strip the continuation indent equal to prompt width.
5. **Ctrl+R Enter accepts and reruns `echo two`, but only the prompts are spoken.** In
   `zsh-history-multiline`, after accepting the search the screen gains a new output row `two`
   identical to an older row on screen; the diff/LCS matches the new row to the old one, so the
   rerun output is silent (`["u@h %", "u@h %"]`). Ignored test
   `zsh_reverse_search_accept_speaks_the_rerun_output`. Also observations: zsh repeats
   `bck-i-search: ...` text on every query character; fish Ctrl+R reads the whole multi-line
   search UI (`search:` + candidate line) on open and on every query character. Suggested fix:
   treat duplicate adjacent output lines after a command as new rows; consider suppressing the
   redrawn search-UI rows in line speech.
6. **zsh without `COMBINING_CHARS` renders the mark as literal `<0301>`.** VTE line becomes
   `u@h % echo e<0301>` (6 scalars); typing the mark speaks `<0301>` and Left says `<` (caret
   jumps 18 → 12). This is zsh's rendering, not a wrong scalar from gorca, but reading the
   placeholder is noise. Ignored test `zsh_without_combining_chars_does_not_read_a_placeholder`.
   Suggested action: document `setopt combining_chars` for zsh configs, or suppress the
   `<\w+>` placeholder in suggestion/echo classification.
7. **Right prompt text is still spoken in prompt-line utterances.** The recall leak is fixed,
   but Enter on `zsh-prompt-right` says `"hi\n<long prompt> [12:34]"` and on `fish-prompt-right`
   says `"... [R]"`; the padded right prompt is read after the prompt. Suggested next fix: when
   reading the prompt row, cut text at the caret (as `command_at` now does) or cluster the
   trailing right-aligned cell run as a separate zone.
8. **Fish attached combining mark is absent from VTE `GetText`.** While the mark is attached to
   `e` on the live prompt, `GetText` contains `...日本😀e` and caret stays at 49 (the mark is not
   counted in the offsets); it appears in the output line after Enter (`é`). In `fish-wide`,
   five Left presses across the RTL run and the combining cluster produced four characters
   (`ح ر م e`) and the caret stayed at 48 for the last press. Environment/VTE quirk, not a policy
   wrong-character bug; recorded in the probe check `fish combining attached omitted by VTE`.
   Needs a decision if fish prompt review must announce the attached mark.
9. **Completion list cap.** zsh's 12-row menu list is spoken as one utterance of the first 8 rows
   (600-character `max_output_chars` cap); a key cancels the queued remainder by design. Fish
   pager lists 6 rows in one utterance. The tab-select speech `/usr/bin/b2sum` matches both
   shells (full path), and zsh Tab1 reads candidate rows before selection.

## V4 / V5 status

- V4 wide correctness on the terminal side is covered by the 15 scenarios: screen ground truth for
  bash/zsh/fish wide typing and caret positions passes, and the policy replay speaks the wide
  output verbatim without splitting graphemes. **Not yet covered:** a daemon-level review-mode
  e2e (`LineSource::Terminal` + review keys) reading wide characters through speech with the
  built `gorca` daemon. That needs the real-VTE daemon runner (`tests/term/run_real_vte.sh` with
  `--reader daemon`) and is recommended as the next block's V4 test.
- V5 (8 h soak) was explicitly excluded by the owner for this block; not run.

## Gates run

- `cargo fmt --all -- --check`: clean (only our test files were formatted with rustfmt; other
  agents' files were not touched).
- `cargo clippy --workspace --all-targets -- -D warnings`: ok (44.8 s).
- `cargo test -p ext-vte`: 107 unit + 1 fuzz + 2 replay + 16 m16 replay passed; 9 m16 ignored
  (8 gaps + diagnostic). The 8 gap tests were verified to fail individually when run with
  `--ignored`; the diagnostic passes.
- `cargo run -p xtask -- deps`: ok (47 crates, 329 packages; env/entry/strings/legacy/host
  feature/secret rules all ok). `strings` and `legacy`: ok.
- `cargo test --workspace`: attempted but aborted when the shared temporary volume filled during
  the build; the build target `/tmp/gorca-m16-target` was removed afterwards and the full
  workspace test suite was not rerun. No code failure was observed; this is a resource limit to
  rerun when disk is free (root had ~4.9 GB free before the workspace build).

## Recommended next fixes (in order)

1. Fish autosuggestion classification in `ext-vte` (keeps every fish user from hearing ghost
   text; ignored test ready).
2. `prompt_markers` default `"➜ "` (one line, unblocks oh-my-zsh prompts; regex workaround already
   verified).
3. Multiline recall: join rows and strip continuation indent (two ignored tests, one function).
4. Menu/pager selection and Ctrl+R search-UI speech tuning (four ignored tests/observations).
5. Right-prompt trimming in prompt-line speech; decide on zsh `COMBINING_CHARS` placeholder and
   fish attached-combining behavior at a product level.
6. Add the V4 daemon review e2e with wide characters and the remaining M16 TUI items
   (`tmux`/`screen`/`vim`/`htop`/`mc`, OSC 133 prompt marks) in the next block.
