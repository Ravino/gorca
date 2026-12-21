# Braille acceptance checklist (M10 / 0.4.0)

Real-display and virtual-display acceptance for braille output (ADR-0009 sections 14.6, 15 and
18; `docs/plan/phase-3.md` M10 and gates B1–B3). The user guide is
[`docs/user-guide/braille.md`](../../user-guide/braille.md) and the settings reference is
[`docs/config-reference.md`](../../config-reference.md#braille).

Run the virtual part in every 0.4.x candidate (no hardware required) and the real-display part
on hardware when the owner/tester has a display (blocking at M20). Record the driver code and
model for each display tested; per-display key quirks become data rows in
`crates/gorca-config/presets/braille.toml` (`[keymap."brl:<driver>".<context>]`), never Rust
branches.

## Safety and isolation

- Virtual runs use only the private harness (`tests/harness/braille/`): a private `brltty` with
  the `vr` driver, a private virtual display peer and a private user/mount/network namespace.
  It never starts or signals the system `brltty.service`, never touches `/var/lib/BrlAPI`, and
  only signals PIDs it recorded. The live desktop, Orca and the a11y bus are never touched.
- Real-display runs need a physical display and a local BrlAPI server. Do not restart the live
  session's brltty service during a shared session; if a test requires restarting brltty, use a
  private instance per ADR-0009 §14.4 or coordinate a maintenance window with the owner.
- Record conditions for every timed run: host load, CPU governor, helper/library versions
  (`libbrlapi0.8`, `liblouis20`, `liblouis-data`, `brltty`), and keep even failing results.

## Setup record

Fill in before testing:

| Field | Value |
|---|---|
| Date, tester | |
| gorca version / commit | |
| Host, kernel, CPU governor, load | |
| `brltty` version, driver code, model | |
| Display columns x rows, cell dots (6 or 8) | |
| Helper path and protocol version (`GORCA_BRAILLE_HELPER` or installed path) | |
| `libbrlapi` / `liblouis` versions | |
| UI language (`en` or `ru`), `braille.table`, `computer_braille`, `dots`, `cursor`, `status_cells`, `verbosity` | |

## 1. Detection and basic output

| # | Step | Expected | Result |
|---|---|---|---|
| 1.1 | Start gorca with a display connected (`braille.enabled = true`, default) | Display becomes active within about 2 s; focus/window content appears; no speech error | |
| 1.2 | Read the helper's reported driver code, columns x rows and cell dots (logs/helper info) | Matches the display; `braille.dots = "auto"` uses 6 or 8 as reported | |
| 1.3 | Set `braille.dots = "6"` on an 8-dot display, then `"8"` on a 6-dot display | Forced 6 masks cells to six dots (no dots 7/8); forced 8 on a 6-dot device shows only the hardware's six dots (documented, no silent replacement) | |
| 1.4 | Disconnect all displays and start gorca | No helper process when `braille.enabled = false`; with enabled and no display, no output and no errors; speech unchanged | |
| 1.5 | Start with `braille.enabled = false`, then `gorca ctl set braille.enabled true` | Helper starts on demand; display shows the current presentation | |

## 2. Focus, caret and change presentations

| # | Step | Expected | Result |
|---|---|---|---|
| 2.1 | Move focus across desktop, GNOME Shell, Terminal, Text Editor, Firefox and a dialog | Each focus shows the same content as speech, with regions separated by a blank cell; roles/states abbreviated under `verbosity = "brief"` | |
| 2.2 | Switch `braille.verbosity = "full"` and repeat | Braille words equal the speech words; names, values and text are never abbreviated in either mode | |
| 2.3 | Type in an editable field (Text Editor, terminal, web input) | Caret line shows the current line with the cursor at the caret; each caret move updates the display | |
| 2.4 | Toggle `braille.focus = false` / `braille.change = false` live | Focus (and caret) or change presentations stop; other presentations and speech are unaffected | |
| 2.5 | Trigger a change on the focused node (check box, slider, text edit) | Change presentation appears immediately (not as a flash), abbreviated under brief | |
| 2.6 | Review/browse the current line, then switch mode | Braille shows the review/browse line that speech describes, with the review/browse cursor | |

## 3. Cursor and selection indicators

Test on an 8-dot display, then repeat on a 6-dot display (or force `dots = "6"`).

| # | Step | Expected | Result |
|---|---|---|---|
| 3.1 | `cursor = "dots78"` (default) | Cursor cell has dots 7 and 8 overlaid; no cursor when off-window | |
| 3.2 | `cursor = "dot7"`, then `"dot8"` | Cursor cell has dot 7, then dot 8 only | |
| 3.3 | `cursor = "blink"` | BrlAPI server cursor blinks on the cursor cell; no dot overlay | |
| 3.4 | `cursor = "off"` | No cursor indication | |
| 3.5 | Select a range of text in an editable field (Shift+arrows) | Selected cells carry dot 7 (before the cursor mask, so the cursor cell in a selection is dots 7+8 on 8-dot); status cell `s` when status cells are on | |
| 3.6 | On a 6-dot display, use each dot cursor style and a selection | All dot styles fall back to `blink`; selection adds no dot 7 mask; status cell `s` still reports it if enabled | |
| 3.7 | Cursor at the end of a line / inside a contraction (contracted table) | Cursor maps to the last cell, or the contraction's first cell; never crashes or misaligns | |

## 4. Panning and cursor follow

| # | Step | Expected | Result |
|---|---|---|---|
| 4.1 | Read a line longer than the display; use page pan left/right (`brl+pan_left`/`pan_right`) | Moves one page of `cols - status_cols` x rows cells; clamps at both ends (last page full, no peek past the last page) | |
| 4.2 | Use half-page pan (`brl+pan_left_half`/`pan_right_half`) and cell pan (`brl+cell_left`/`cell_right`) | Moves by `max(1, page/2)` and by 1 cell; all clamp correctly | |
| 4.3 | Pan away from the cursor, then move the cursor within the line | Minimal scroll keeps the cursor visible; a new line/focus resets the viewport and centres only if the cursor is off the first page | |
| 4.4 | Multi-row display (rows > 1) | Text wraps row-major over all rows; status cells repeat on every row; routing and cursor follow match the wrapped layout | |
| 4.5 | Pan while speech is speaking | Speech is not interrupted, stopped or changed; pan never advances the epoch | |
| 4.6 | Pan with no display ready | Silent no-op, no error | |

## 5. Display keys

Verify the canonical bindings apply in the right context and that keys the user did not bind
are swallowed (input help says the braille key is unbound).

| # | Step | Expected | Result |
|---|---|---|---|
| 5.1 | `brl+line_up`/`line_down`, `brl+top`/`bottom`, `brl+line_start`/`line_end`, `brl+win_up`/`win_down` in focus/review | Move the review cursor/line/page/top/bottom/start/end by the shipped `global` bindings; normal command speech applies | |
| 5.2 | Same keys in browse mode | Move the browse cursor by line, page, top/bottom and line start/end (shipped `browse` bindings) | |
| 5.3 | Same keys in the chooser and prompt | Chooser: prev/next, page, first/last. Prompt: cursor left/right, home/end, history prev/next (as bound) | |
| 5.4 | With `extended_keys = false`, press function, `pref_menu`, `info` and `help` keys on the display | Keys are left to brltty (brltty functions, not gorca commands); no gorca binding fires | |
| 5.5 | With `extended_keys = true`, bind e.g. `"brl+fn1" = "info.where_am_i"` and press it | Command executes; unknown extended commands are ignored/counted; unbound canonical keys are swallowed | |
| 5.6 | `brl+refresh` | Redraws the current presentation and retries a lost connection; silent | |
| 5.7 | Bind a braille command to a keyboard chord (`gorca ctl commands bind global ... braille.pan_right`) and press it | Works like the display key; `gorca ctl commands list` lists the `brl+` bindings | |
| 5.8 | Enter input help and press bound and unbound braille keys | Bound key describes its command help; unbound key reports the unbound braille key message; routing keys are dropped in input help | |

## 6. Routing keys

Test each row in focus/edit, review and browse as stated. Routing on a status cell, padding,
off-window content, a withheld presentation or a stale frame must be a no-op.

| # | Step | Expected | Result |
|---|---|---|---|
| 6.1 | GNOME Text Editor: edit text, route to a different cell in the line | Text caret moves there and the line is re-brailled at the new offset; app caret confirms; no link activation | |
| 6.2 | GNOME Text Editor: enter review, route on a review line | Review cursor moves to that character/zone; review cursor and display follow | |
| 6.3 | GNOME Terminal: terminal view, route on a cell | Caret moves in the terminal input/edit as supported; display re-brailles; no stray activation | |
| 6.4 | GNOME Terminal: review line, route on a cell | Review cursor moves to that cell in the review line | |
| 6.5 | Firefox browse: route on a link, text, form field and heading | Browse cursor moves to that offset without activating the link; heading/form field matches; display re-brailles | |
| 6.6 | Firefox review: route on a review line | Review cursor moves to that character/zone | |
| 6.7 | Route on a status cell, overflow padding or a cell past the content | Nothing happens, no cursor move, no speech | |
| 6.8 | Route in chooser and prompt | Ignored (not implemented in 0.4.0), counted, no cursor move | |
| 6.9 | Route while a flash notice is shown | Ignored; the flash restores as normal | |
| 6.10 | `braille.routing_keys = false`; press a routing key | Key is left to brltty; gorca does not move the cursor | |

## 7. Tables

| # | Step | Expected | Result |
|---|---|---|---|
| 7.1 | Russian UI, Russian literary text (default `ru-litbrl.ctb`) | Literary Russian cells; Cyrillic capitals indicated by the table (dot 7), no invented cap sign | |
| 7.2 | Terminal and editable fields under `computer_braille = "auto"` | Russian computer braille (`ru.ctb`) in terminal/editable/code-like fields; Latin letters with dot 8 and capitals dots 7+8 | |
| 7.3 | English literary text (default `en-us-g1.ctb`) | Uncontracted English literary cells; Latin capitals per table | |
| 7.4 | Set `braille.table = "en=en-us-g2.ctb"` and read English prose and an editable field | Contracted Grade 2 in prose; `computer_braille = "auto"` keeps computer braille in editable fields; cursor in a contraction maps sensibly | |
| 7.5 | Mixed Russian/English line or field | Tables switch at the language boundary; contractions do not span regions | |
| 7.6 | Digits, punctuation and unknown characters | Rendered per the selected table; no panic, no missing cell for known characters | |
| 7.7 | `computer_braille = "always"` and `"never"` | Forced computer (except 6-dot fallback) or literary everywhere | |
| 7.8 | On a 6-dot display with `computer_braille = "always"` or an editable field | Computer request falls back to the language's 6-dot literary table; counted; no dots 7/8 leakage | |
| 7.9 | Set an invalid `braille.table` name (e.g. `en=no-such-table.ctb`) | Previous working table (or registry default) stays; `TableFallback` notice spoken once when `report.braille = true`; `gorca config check` accepts the syntax and the helper rejects at runtime | |
| 7.10 | Bare table override (`table = "en-us-g2.ctb"`) with English UI | Applies to the UI language; other content languages keep their registry tables | |

## 8. Status cells

| # | Step | Expected | Result |
|---|---|---|---|
| 8.1 | `status_cells = "off"`/`"left"`/`"right"`/`"both"` | 0/1/1/2 reserved columns; content uses the remaining width; live change re-layouts immediately | |
| 8.2 | Switch focus, browse, review, chooser, prompt, pass-through and input help | Left glyph is the BRF mode letter (`f`, `b`, `r`, `c`, `p`, `t`, `h`), dots 1-6 only, on every row | |
| 8.3 | Trigger withheld content, a flash, a selection, and overflow right then left | Right glyph priority: `x` withheld, `m` flash, `s` selection, `>` overflow right, `<` overflow left (both overflows show `>`), else blank | |
| 8.4 | Use a display narrower than 8 content columns after reserving | Status cells are suppressed (once) so content remains usable | |
| 8.5 | Route on a status cell | No-op; status cells have no routes | |

## 9. Notices, flash and reconnect

| # | Step | Expected | Result |
|---|---|---|---|
| 9.1 | Trigger a notice/confirmation or incoming notification with `braille.flash = true` | Shown as a flash, restored to the previous frame after 2 s; a newer presentation replaces it; a newer flash restarts the timer | |
| 9.2 | `braille.flash = false` | Notices do not replace the display; speech unchanged | |
| 9.3 | Unplug the display and replug it | Helper detects loss, reconnects with backoff (<= 500 ms steps) and redraws the last presentation within 2 s; loss/restore shorter than 2 s is silent; longer loss speaks lost and restored once when `report.braille = true` | |
| 9.4 | Restart brltty while gorca runs | Reconnects within 2 s; last presentation redrawn; no daemon restart; speech uninterrupted | |
| 9.5 | Kill the helper process (recorded PID) or stall it | Client restarts it with backoff; display recovers within 2 s; speech L1 unaffected; no other process is signalled | |
| 9.6 | Stop and start the daemon with a display connected | Display reconnects and repopulates from the current focus | |
| 9.7 | Resize the config `display_size` and a real/`vr` display resize (wider and narrower) | New dimensions applied without crash; content re-laid out; shrink works (libbrlapi handle size refreshed) | |
| 9.8 | Set `report.braille = false` | No spoken braille notices (lost/restored, unavailable, table fallback); display behavior unchanged | |

## 10. Secrets (fail closed)

Use a canary string in each field and inspect the display, helper input/logs, translation cache,
explain/diagnostics and speech history. There must be zero canary occurrences and routing must
do nothing.

| # | Step | Expected | Result |
|---|---|---|---|
| 10.1 | Password field (login, dialog, web form) | Field shows the localized hidden marker (`hidden` / `скрыто`) with no cursor mapping, route or length; surrounding name/role stay | |
| 10.2 | Sensitive application in `[security] sensitive_apps` (e.g. KeePassXC or `pinentry`) | Whole presentation withheld: only the marker region, no title/name/value/spans/routes; status flag `x` if enabled | |
| 10.3 | Modal polkit/password prompt | Whole prompt subtree withheld; only the marker; routing ignored | |
| 10.4 | Firefox/Chromium private/incognito window | Whole window/document withheld; only the marker | |
| 10.5 | Terminal password prompt (`sudo`/`ssh` prompt) | Secret line shows the marker; surrounding lines normal; terminal session secret as a whole withholds the whole display | |
| 10.6 | Review/browse a secret line or secret document | Withheld marker; no route; no content in any log/diagnostic | |
| 10.7 | Route on withheld content | No-op, counted, no speech | |
| 10.8 | Check helper inputs, cache, journal/logs, explain and diagnostics bundle | Zero canary hits; counters contain only counts/enums/table names | |

## 11. Hot reload, settings and localisation

| # | Step | Expected | Result |
|---|---|---|---|
| 11.1 | Change each `[braille]` key and `report.braille` live with `gorca ctl set` and the settings app | Applied live (<= 100 ms), no restart, no speech interruption; `enabled` starts/stops the helper; table/language re-translates; cursor/status/dots re-layout | |
| 11.2 | `gorca ctl get braille.cursor`; `gorca config check` with a bad value | Effective value and layer/source reported; bad enum/range/driver table diagnosed with defaults kept, gorca still starts | |
| 11.3 | `gorca ctl commands list`; `gorca ctl commands bind` | Shows `brl+` bindings; binding a `brl+...` chord works through Control1; unknown braille key is refused/diagnosed | |
| 11.4 | Run in Russian UI and English UI | Markers, unbound-key message, notices, settings labels and abbreviations are localised (en+ru); abbreviations fall back to the full word when absent | |
| 11.5 | Restart after upgrading a schema-7 config | Schema migrates to 8, comments/unknown keys preserved, new `[braille]` keys take defaults | |

## 12. Gates B1–B3 and quantitative checks

Measured by the perf-engineer on a quiet host (PR-10 procedure) with the private virtual-display
harness; record the report path, load and governor. On a real display, confirm the qualitative
behaviour of the same flows and record any observed lag.

| Gate | What is measured | Target / ceiling | Recorded value | Result |
|---|---|---|---|---|
| B1 focus | Focus change -> BrlAPI write (helper `Show` -> `Shown` and virtual peer dots; gorca-side) | p99 <= 5 ms target, <= 15 ms ceiling | | |
| B1 caret | Caret move -> BrlAPI write (Text Editor and Terminal) | p99 <= 5 ms target, <= 15 ms ceiling | | |
| B2 routing (gorca-side) | Injected `vr` Route -> cursor moved and re-brailled (Text Editor, Terminal, Firefox browse) | p99 <= 5 ms target, <= 15 ms ceiling; app `SetCaret` IPC reported separately and excluded | | |
| B3 unplug/replug/brltty restart during L1 | L1 keypress-to-speech p99 baseline vs during events; reconnect; lost/stale speech; daemon restarts | L1 Δp99 <= 0.5 ms; reconnect <= 2 s; 0 lost/stale speech; 0 daemon restarts | | |
| Helper stall/crash isolation | SIGSTOP/SIGKILL of the recorded helper during L1 | L1 Δp99 <= 0.5 ms; helper restarted; display recovers <= 2 s | | |
| Translation/cache cost | Frame translation p99 and cache hit rate on caret/pan loops | p99 <= 1 ms; >= 90% cache hits | | |
| Zero-display neutrality | L1 Δp99 with braille enabled/no display and disabled; helper process count | Within noise; no helper process while disabled | | |
| Secret canary | CH4-style sweep over password, X-5, X-6, X-10, terminal secret line | 0 canary hits; 0 cursor moves on secret cells | | |
| Golden liblouis corpus | Exact cells and position arrays on the pinned table set (liblouis 3.33.0) | 100% pass; explicit SKIP only if liblouis is absent | | |
| Hot reload | Each `[braille]` key and `report.braille` applied live | <= 100 ms, no restart, no speech interruption | | |

## 13. Virtual-display acceptance (no hardware)

Run these in every 0.4.x candidate; attach the harness JSON report (`--json FILE`).

| # | Check | Command / method | Expected | Result |
|---|---|---|---|---|
| 13.1 | Pure crate tests | `cargo test -p gorca-braille` | All pass (cells, tables/policy, override grammar, layout, routes, cursor, status cells, flash, protocol, state-machine exhaustive tests) | |
| 13.2 | Golden liblouis corpus | `cargo test -p gorca-braille-brlapi --test golden` | 100% exact cells and position arrays on liblouis 3.33.0; explicit SKIP if liblouis is absent (never silent pass) | |
| 13.3 | Helper protocol tests | `cargo test -p gorca-braille-brlapi --test protocol` | Round-trip, malformed/overlong frames rejected, bounded; no panic | |
| 13.4 | Virtual `vr` harness | `tests/harness/braille/run.sh` | All scenarios pass: `connect`, `write` (exact cells + `Shown`), `routing`, `display_keys`, `resize` (grow and shrink), `unplug_replug`, `brltty_restart`, `helper_kill`, `malformed_input`; reconnect <= 2 s; any SKIP printed explicitly | |
| 13.5 | Harness self-tests | `tests/harness/braille/run.sh --selftest-only` | Codec, `vr` peer, launcher, namespace isolation and environment checks pass | |
| 13.6 | Recorded pipeline tests | `cargo test` (workspace, including `gorca-core` braille tests and `gorca-config` migration tests) | Recording `BrailleOut` tests cover focus/change/review/browse/chooser/prompt/notice, gates, withheld, PresentId/Epoch ordering, coalescing, Ready re-presentation, zero emission when not Ready; schema 7 fixture migrates to 8 | |
| 13.7 | Static gates | `cargo fmt --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test`; `cargo xtask deps`; `strings`; `legacy` | All green; no literal user-facing strings; `gorca-braille` neutral and token-free; legacy bans cover the new crate | |
| 13.8 | i18n completeness | catalog tests and `cargo xtask strings` | 100% en+ru keys; abbreviations fall back to full words; PR-7/PR-11 pass | |
| 13.9 | Harness facts and caveats | Read `tests/harness/braille/README.md` | Known virtual-driver limits accepted (`fn1` unreachable on brltty 6.7 `vr`, `KEY_FUNCTION n` mapping, 1-based wire routing converted by helper, libbrlapi display-size cache handled on shrink) | |

## 14. Per-driver rows to record

For every real display tested, record any key whose hardware label or BrlAPI code does not
match the shipped generic bindings; the fix is a data row in
`crates/gorca-config/presets/braille.toml` (or a user config row documented in the guide), not
code.

| Driver code | Model | Key label | BrlAPI command received | Needed binding / action | Row added (file, date) |
|---|---|---|---|---|---|
| | | | | | |
| | | | | | |

## Sign-off

| Part | Result (PASS / FAIL / PENDING) | Notes / report path |
|---|---|---|
| Virtual acceptance (section 13) | | |
| Real-display checklist (sections 1–11), if hardware exists | | |
| Gates B1–B3 (section 12) | | |
| Secret canary sweep | | |
| Virtual-only sign-off (no hardware; M20 pending) | | |
