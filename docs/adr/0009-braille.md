# ADR-0009: Braille output and the BrlAPI backend (M10)

- **Status:** Accepted (2026-12-21), implemented and reviewed; owner answers in §19 marked
  proposed remain open and follow the recorded defaults. Amended 2026-12-21 (§8.2, §8.3) to
  record the as-built helper watchdog and BrlAPI key acceptance; amended 2026-12-21 (§6.6) to
  decouple braille visual latency from speech coalescing holds for B1.
- **Date:** 2026-12-21
- **Deciders:** architect; owner for §19 (Q-B1..Q-B10)
- **Amends:** ADR-0001 §6.1/§6.2 (the Braille actor is a supervising client plus a disposable
  helper process), §8.1/§8.3 (braille shares the presentation source and the epoch, never blocks
  speech), §11 workspace and dependency rules (new `gorca-braille` crate, helper binary,
  `unsafe_code` exception for the helper's FFI module); ADR-0005 (seven new commands, the
  `brl+` chord namespace, keymap driver layers, `[braille]` settings, config schema 8);
  ADR-0010 (catalog abbreviations and new keys); ADR-0022 (braille consumes `Redacted`).
- **Related:** ADR-0002 (secret marks and PR-0), ADR-0006 and ADR-0035 (review lines and zones),
  ADR-0007 (text/caret, scalar offsets), ADR-0011 (settings schema and Control1),
  ADR-0013 (supervision), ADR-0016 (profile scopes), ADR-0033 (cues),
  ADR-0034 (chooser/prompt/ListEntry).
- **Milestone:** M10, release 0.4.0 (`docs/plan/phase-3.md` §1.1, §5).
- **Inputs:** `docs/plan/phase-3.md` M10 (lines 377–400), gates B1–B3 (lines 231–233),
  PR-7/PR-11/PR-12 (lines 198–216), Q4 (line 815), ownership and conflict rules (lines 738–767);
  `docs/status.md`; `docs/config-reference.md`; ADR-0001, ADR-0002, ADR-0005, ADR-0006, ADR-0007,
  ADR-0010, ADR-0011, ADR-0013, ADR-0016, ADR-0022, ADR-0034, ADR-0035; tree at 0.3.2.
  Platform facts were verified on 2026-12-21 on Debian 13 against installed `libbrlapi0.8`
  6.7-3.1+deb13u5, `python3-brlapi`, `liblouis20`/`liblouis-data` 3.33.0-1 and the headers/docs of
  the matching Debian packages `libbrlapi-dev`, `liblouis-dev` and `brltty` 6.7-3.1+deb13u5
  (downloaded and extracted only; no package was installed and nothing was executed from the
  extraction). `refs/` is absent since 2026-12-19 (the offload was dropped), so prior-art
  citations use the recorded reports under `docs/reports/` and the verified headers; the full
  verification log is `docs/reports/2026-12-21-architect-block040-braille.md`.

## 0. Changelog

- 2026-12-21: first version, proposed. No code change.
- 2026-12-21: amendment after implementation/review (§8.2, §8.3, matching references in §2,
  §8.6, §12 B-6, §13, §14.4–§14.5 and §18): the helper runs a hard-exit watchdog
  (200 ms `shutdown(fd)`, `_exit(75)` at 1500 ms, covering pre-fd `openConnection` and
  `enterTtyMode`) and accepts Braille
  keys through `ignoreAllKeys` plus explicit `acceptKeys` ranges that exclude `RESTARTBRL`
  (brltty 6.7 unplug stall 2.5–2.8 s; harness reconnect 0.033 s).
- 2026-12-21: B1 latency amendment (§6.6): braille renders the newest accepted cached focus
  and held caret offset immediately with its own latest-wins 2 ms trailing coalescing window
  (leading edge immediate, at most 500 builds/s under a 10k events/s storm); speech
  `STORM_HOLD`/caret `HOLD`, key correlation, epoch advance and E-2 stale-speech cancellation
  are unchanged. Duplicate settled Show is suppressed; superseded timer/reply cannot emit.

## 1. Context

### 1.1 What exists today (0.3.2)

- The only braille code is a placeholder: `gorca-output-api/src/braille.rs` defines a
  synchronous `BrailleBackend { caps() -> BrailleCaps{cells}, show(&[BrailleRegion], Epoch) }`
  and `gorca-braille-brlapi/src/lib.rs` (35 lines) always reports "no display". The chooser
  presenter (`crates/gorca-core/src/chooser/present.rs:221-228`) builds `BrailleRegion`s from the
  same tokens as speech and two tests (`:322-347`) assert the text equals speech; they exercise a
  `VirtualBraille` implementing the stub. ADR-0001 §8.1 shows a Braille actor in the output
  diagram and §8.3 defers it: "Braille is unchanged: BrlAPI, same epoch, and its own ADR later".
  §11 lists `gorca-braille-brlapi/` as a stub; no `gorca-braille` crate exists.
- The core already contains everything the presentation side needs:
  - `PresIr` v1 (`crates/gorca-present-ir/src/lib.rs`), `Field.span: Option<FlatSpan>`
    (`:589-605`, "a range of the node's flat text a field was taken from (braille routing, M10)"),
    `FieldFlags::SECRET`/`IrFlags::SECRET`, and `PresIr::redacted() -> Redacted` (`:677-717`):
    secret field content becomes empty and its span is cleared because a span leaks length; a
    `Redacted` value is the only form "a plugin, a log or a braille display may be given".
  - The pipeline `compose -> PresIr -> edit/dedupe -> render -> Token` in `gorca-present`; render
    is the only producer of text (`render.rs:111-147`). `Reason` covers Focus, FocusAncestor,
    BrowseLine, QuickNav, SayAll, Review, Change, ListEntry, WhereAmI, Window, Notice, Ext.
  - Review: one cursor (`ReviewCursor`/`ReviewPos`), `LineModel` with `lines`, `zones`,
    `Zone { node, kind, text, rect, name }`, `secret_lines`, `ReviewLines::zone_at(line, scalar)`
    (ADR-0006, ADR-0035); review commands map `CoreCmd` to `RCmd` (`review/commands.rs:141-189`)
    and enter review from focus/browse on demand (`cursor_or_enter`, `:393`, `:568`).
  - Browse: line text comes from `speakable::text_in` (`speakable.rs:1-70`), which masks secret
    nodes with U+2022 at the same length, so flat offsets stay aligned; browse cursor moves in
    `browse/commands.rs:169-210`; `WebDoc` exposes `text_len`, `at_offset`, `offset_of`.
  - Text/caret (ADR-0007): `TextState`, `TextMsg`, `TextOp::SetCaret`, `gorca-text` scalar-offset
    segmentation; offsets are Unicode scalar offsets (TU-1).
  - Chooser/prompt (ADR-0034): `ListPresentation { ir: PresIr, tokens }` (`chooser/present.rs`);
    modal keymap contexts `Chooser`/`Prompt`; `chooser.*`/`prompt.*` commands exist.
  - Secret model (ADR-0002, ADR-0022): X-1 password roles, X-5 `[security] sensitive_apps`,
    X-6 modal prompts, X-10 private/incognito browser windows, X-11 terminal secret lines;
    `SemFlags::SECRET`, `NodeSnapshot::is_sensitive`, review `secret_lines`, browse masking.
  - Epoch: `EpochCell` (`gorca-model/src/ids.rs:38`, ADR-0001 §3.4, E-1..E-3). Reader effects are
    applied in `gorca-core/src/runtime.rs:1977-1989` (`Speak` -> `shared.speech.submit(...)`,
    `Cue` -> `shared.cues.play(...)`); `ReaderEffect` and `ReaderSenders`/`ReaderInbox` are in
    `gorca-core/src/reader.rs:182-317, 379-395`. Builders (`with_speech`, `with_cues`, ...) are
    at `runtime.rs:525-540`; the daemon wires subsystems through additive `wire_*` functions in
    `gorca-daemon/src/wire.rs` (CF-2).
  - Keymap/commands (ADR-0005): closed `CoreCmd` with `CmdSpec { cmd, name, available, contexts,
    max_press, interrupts, bypass, help }` in `gorca-core/src/commands/table.rs`, compiled from
    TOML presets (`crates/gorca-config/presets/*.toml`) and user `[keymap.<context>]` tables
    (`keymap.rs`: `ContextName` six contexts `:19-26`, `ChordSpec` `:80-88`, `parse` `:143`,
    `CompiledKeymap` and `lookup` in `gorca-input-api/src/keymap.rs:146-205`). `KeyClass`/
    `KeyIntent` are in `gorca-input-api/src/event.rs:97-132`; the input lane classifies keys and
    owns epoch advance (K-3) and learn mode. `[keymap."app:<id>".<ctx>]` is ignored until
    extension keymaps exist (`gorca-config/src/load.rs:793-800`).
  - Settings: `SCHEMA = 7` (`gorca-config/src/settings.rs:10`), `SETTINGS: &[SettingDef]`
    (`:1959`), `SettingDef` with `Apply::{Live, Restart}`, `KeyScope::{Base, App, Doc, Focus}`,
    `vendor`, `privacy` (`:1779-1812`), central `classify()` (`:1831+`), schema migration chain
    (`load.rs:111-166`), docs generated from the table (`docs/config-reference.md`), settings app
    pages generated from schema (ADR-0011). Profiles resolve settings per trigger (ADR-0016).
  - i18n (ADR-0010): `gorca-i18n` builds `MsgId` from English catalog keys (`catalog/en/*.msg`,
    `catalog/ru/*.msg`), `msg!`/`t`, placeholders `{name}` and plurals; `roles.msg` holds
    `role-*`, `aria-*`, `state-*` words; `xtask strings` enforces PR-7 (no literal user-facing
    text); PR-11 requires en+ru.
  - Dependency rules: `xtask/src/deps.rs` (`NEUTRAL` `:38-60`, `TOKIO_FREE` `:79-88`, `CONCRETE`
    `:94-105`, rules 1–13); legacy bans cover `crates/gorca-braille-brlapi/`
    (`xtask/src/legacyrule.rs:103`). Workspace lints deny `unwrap/expect/panic` and `unsafe_code`
    (allowed per module with `#![allow(unsafe_code)]` + `// SAFETY:` in `gorca-rt`/`gorca-dbus`;
    ADR-0001 §11 rule 6).
  - Release: the portable binary is static musl with no dynamic loader and cannot dlopen glibc
    shared libraries; v0.1.0 failed to dlopen glibc `libxkbcommon.so.0`, which is now statically
    linked (`docs/release/portable.md:6, 11-25, 55-60`). `libbrlapi` and `liblouis` are glibc
    system libraries.

### 1.2 Platform facts verified for this design

| # | Fact | Source (Debian 13, 2026-12-21) |
|---|---|---|
| P-1 | BrlAPI default endpoint is the Unix socket `/var/lib/BrlAPI` (`BRLAPI_SOCKETPATH`) and TCP port 4101 (`BRLAPI_SOCKETPORTNUM`); `BRLAPI_HOST`/`BRLAPI_AUTH` override; default auth is `keyfile:/etc/brlapi.key+polkit`. `brltty` allows `-A auth=none` for tests. | `brlapi.h` constants and `brlapi_connectionSettings_t` docs; `brltty(1)` `-A`; `brltty` binary strings |
| P-2 | BrlAPI writes do **no** contraction/expansion: "Text is translated by the server one to one ... If contraction/expansion is desired, the client should perform it itself (e.g. thanks to liblouis) and send the resulting dot patterns." Unicode braille is `U+2800` + mask; dots are ISO/TR 11548-1 (bit 0 = dot 1 ... bit 7 = dot 8). | `brlapi.h` `brlapi_writeText` docs |
| P-3 | BrlAPI 0.8.6 has **no status-cell/status-area API**: `brlapi_param.h` has only `/* TODO: status area */` (line 51). Queryable parameters include `DRIVER_CODE` (3), `DEVICE_MODEL` (5), `DISPLAY_SIZE` (6, `{u32 cols, u32 rows}`), `DEVICE_IDENTIFIER` (7), `DEVICE_ONLINE` (9), `DEFINED_DRIVER_KEYCODES` (23), `DEVICE_CELL_SIZE` (31, dots per cell). | `brlapi_param.h` |
| P-4 | Handle API exists (exported in `libbrlapi.so.0.8.6`): `brlapi_getHandleSize`, `brlapi__openConnection/closeConnection/getFileDescriptor`, `brlapi__enterTtyMode`, `brlapi__writeDots`, `brlapi__writeWText`, `brlapi__write`, `brlapi__readKey`, `brlapi__acceptKeys/ignoreKeys`, `brlapi__getParameter/watchParameter`. Without a handle the library uses one global connection. `enterTtyMode(tty, NULL)` returns driver-independent commands (`BRL_CMD_*`); a driver name returns driver-specific codes. `ignoreKeys` gives keys back to brltty rather than the application; key sets reset on every `enterTtyMode`. | `brlapi.h`, `brlapi_keycodes.h`, `brlapi_constants.h`; `nm -D libbrlapi.so.0.8.6` |
| P-5 | Key code layout: flags bits 63–32, type bits 31–29 (`BRLAPI_KEY_TYPE_CMD = 0x2000_0000`, `SYM = 0`), command block bits 28–16, argument bits 15–0. `ROUTE` block = 1, argument = 0-based display cell (top row first across rows); `FWINLT`/`FWINRT` = 23/24, `HWINLT`/`HWINRT` = 21/22, `CHRLT`/`CHRRT` = 19/20, `LNUP`/`LNDN` = 1/2, `TOP`/`BOT` = 9/10, `LNBEG`/`LNEND` = 27/28, `HOME`/`BACK` = 29/30, `WINUP`/`WINDN` = 3/4, `REFRESH` = 127, `PREFMENU` = 52, `HELP` = 49, `INFO` = 50; `BRLAPI_KEY_SYM_FUNCTION = 0xFFBE`. `readKey(0)` drains pending keys; returns -1 with `EINTR` on a signal or parameter notification and must be retried, not treated as a disconnect. | `brlapi_constants.h`, `brlapi_keycodes.h`, `brlapi.h` |
| P-6 | `brlapi__writeDots(handle, dots)` takes one ISO byte per display cell (`cols * rows`; multi-row order verified in 0.4b). `brlapi__writeWText(handle, cursor, wchars)` writes a NUL-terminated wide Unicode text (U+2800 + mask), wrapping over lines, padded/truncated to the display; `cursor` 0 = off, 1 = first cell, -1 = leave; the cursor is a full-display cell index. `brlapi_writeWin` exists only on Windows; on Linux the write entry points are `brlapi__writeDots`, `brlapi__writeWText`, and `brlapi__write` (UTF-8/locale `const char *text` with `brlapi_writeArguments_t`). | `brlapi.h:540-610, 1460-1500`; `nm -D libbrlapi.so.0.8.6` |
| P-7 | liblouis 3.33: `lou_translate(tableList, in, &inlen, out, &outlen, typeform, spacing, outputPos, inputPos, cursorPos, mode)`; modes `noContractions = 1`, `compbrlAtCursor = 2`, `dotsIO = 4`, `compbrlLeftCursor = 32`, `ucBrl = 64`, `noUndefined = 128`. `dotsIO` output is `LOU_DOTS (0x8000) | dots` (bits 0–7 dots 1–8; dots 9–15 are virtual). `outputPos` has one entry per input character, `inputPos` one per output cell, `cursorPos` maps an input cursor to an output cell. `widechar` is 4 bytes on Debian (`typedef unsigned int`; Python binding encodes UTF-32), so code must query `lou_charSize()` and map UTF-16 units to scalars when it is 2. Tables are in `/usr/share/liblouis/tables`. | `/usr/include/liblouis/liblouis.h`; runtime probe |
| P-8 | Verified table names: Russian literary `ru-litbrl.ctb`; **Russian computer braille is `ru.ctb`** (index "Russian, computer", caps = dot 7, Latin = dot 8, Latin caps = dots 7+8); `ru-ru-g1.ctb` contracted; `ru-litbrl-detailed.utb`. `ru-compbrl.ctb` is *not* computer braille: its header describes a program-source alternative literary table — the plan's "`ru-compbrl`" remark (phase-3 line 399) is corrected here. English: `en-us-g1.ctb`, `en-us-g2.ctb`, `en-ueb-g1.ctb`, `en-ueb-g2.ctb`, `en-us-comp8.ctb` (8-dot computer, dot 7 caps), `en-us-comp6.ctb`, `en-GB-g2.ctb` (case-sensitive file name), `en-gb-comp8.ctb`. There is no `en-gb-g2.ctb` (lowercase). | directory listing and `lou_checkTable`/translation probes from `/usr/bin/python3` + `louis` |
| P-9 | liblouis cost is negligible at the target budgets: 53-char Russian literary line p50 28.2 µs / p99 43.4 µs; Russian computer 6.2/6.9 µs; 64-char English g1 12.7/14.2 µs, g2 20.7/22.2 µs, computer 5.4/6.1 µs; 500-char lines 79/88 µs (g1), 89/98 µs (g2). Position arrays: `en-us-g2` "Hello world, the quick brown fox." (35 scalars) -> 25 cells, cursor input 6 -> output 7, `inputPos`/`outputPos` map contractions; `ru.ctb` "Привет мир" first cell `0x4F` = `0x0F` ('п') OR dot 7 capital. | Python `louis` 3.33, 2000 iterations per sample, 2026-12-21 |
| P-10 | brltty's Virtual Braille Display driver `vr` speaks a line protocol over a Unix socket or TCP: the display sends `cells <cols> [rows]` (first message), `quit`, `<BasicCommand> [state]` (BRL_CMD names, e.g. `LnDn`), `<CellCommand> <n>` (1-based, e.g. `Route 1`), `<KeyCommand> [n]` (e.g. `Function 3`); the driver sends dots, visual string, status dots and attributes. It is unauthenticated, so it is test-only and must listen on a private socket. | `Virtual.README.gz` from `brltty` 6.7-3.1+deb13u5 |
| P-11 | The portable release `gorca` is static musl (`ldd` = statically linked, no `PT_INTERP`, no `GLIBC_*`), so it cannot dlopen glibc libbrlapi/liblouis; the settings app is already an optional sidecar with system dependencies. | `docs/release/portable.md:6, 11-25, 55-60`; `docs/release/gitlab-ci.md` |
| P-12 | Test host state: no braille hardware, no `brltty` binary/service, no `/etc/brlapi.key`, no `/var/lib/BrlAPI`; `libbrlapi0.8`, `python3-brlapi`, `liblouis20`, `liblouis-data` installed; `brltty` exists in the Debian 13 archive (not installed). | package queries, 2026-12-21 |

### 1.3 Prior art and lessons

| System | Practice | Lesson for gorca |
|---|---|---|
| Orca (`braille.py`, `presentation_manager.py`; recorded in `docs/reports/2026-10-12-architect-prior-art.md`) | `braille.py` is ~2.9k lines with ~148 `_generate_*` braille methods beside ~211 speech generators; speech, braille and sound are generated separately by the presentation manager; a BrlAPI worker thread is guarded by a coarse 5 s task watchdog (`braille.py:119, 286-287, 518-554`). | Duplicating presentation logic per output drifts and costs 300+ generators; gorca uses one `PresIr` and lets braille add only abbreviations. A 5 s watchdog is far too coarse for B1/B2 (5 ms target); deadlines must be per operation and must never block the Reader. |
| BrlAPI `writeText` / `write` | One-to-one Unicode braille mapping, no contractions; comments in the header direct clients to liblouis. | Translation must be client-side; sending text to brltty would silently produce uncontracted/wrong cells for literary tables and computer braille. |
| NVDA braille (reported practice) | Display driver model with regions, cursor indicators, status cells; liblouis tables with contracted and computer modes. | Regions plus per-cell source mapping must be first-class; status cells are part of the output model, not a logging feature. |
| Odilia | No braille implementation. | Nothing to reuse; confirms this block starts from zero. |
| Liblouis `compbrlAtCursor` | Expands the word around the cursor in a contracted literary table so editing is possible. | Auto policy uses computer braille in editable fields and terminals; `compbrlAtCursor` remains the fallback when a user forces a contracted literary table. |
| gorca release precedent (v0.1.0/libxkbcommon) | Static-musl binary could not dlopen glibc libxkbcommon; libxkbcommon was linked statically into the daemon. | Linking glibc libbrlapi (polkit/auth) and liblouis statically is not viable for the portable bundle; an optional dynamically linked helper process keeps the daemon portable and adds crash and deadline isolation. |

### 1.4 Requirements this ADR must satisfy

From `docs/plan/phase-3.md` M10 (lines 377–400) and the gates (lines 231–233):

- **User-testable increment:** with a BrlAPI display (or a virtual display), focus, caret, review
  and browse lines are shown; panning, routing keys and display keys move the caret or review
  cursor; braille follows the UI language (Russian and English tables, computer braille in
  terminals and fields, contracted English optional); flash messages for notices.
- **B1:** focus / caret move -> BrlAPI write, target 5 ms, ceiling 15 ms, gorca-side p99.
- **B2:** routing key -> caret or review cursor moved and re-brailled, target 5 ms, ceiling 15 ms
  gorca-side, app IPC measured separately.
- **B3:** display unplug, replug or private brltty restart during L1 runs: L1 Δp99 <= 0.5 ms,
  reconnect <= 2 s.
- **Scope:** pure `gorca-braille` (cell model, regions, cursor shapes, routing map, 6/8-dot,
  contraction/expansion policy); liblouis translation off the Reader lane with a deadline, result
  applied by epoch; BrlAPI client with deadlines and reconnect state machine; output scheduling
  sharing epochs with speech but never waiting on speech; braille key commands merged into the
  ADR-0005 keymap with per-display-driver bindings as data; braille-only verbosity (abbreviated
  roles from the catalog); secret fail-closed handling; testing without hardware plus a real
  display checklist. **No bake-off** (plan line 395).
- **Constraints:** R3 non-blocking (ADR-0001), PR-7 catalog-only strings, PR-11 en+ru, PR-12
  safety net, PR-9/schema migration (CF-8), live-session safety (private sessions only), static
  musl portable release.

## 2. Decision (summary)

1. **New pure crate `gorca-braille`** (no tokio, no I/O, no FFI; depends on `gorca-model` and
   `smallvec`/`thiserror` only): cell model (`Cell(u8)`, ISO/TR 11548-1 bit 0 = dot 1), presentation
   and region DTOs, route maps, table policy and verified ru/en registry, layout/viewport/cursor/
   selection/status cells, flash rules, pure link/frame state transitions and the helper protocol
   codec. Added to `NEUTRAL` and `TOKIO_FREE` in `xtask/src/deps.rs`.
2. **`gorca-braille-brlapi` becomes a daemon-side supervising client plus a separate helper
   executable** in the same package (`gorca-braille-helper`, host glibc build). The helper
   `dlopen`s `libbrlapi.so.0.8` and `liblouis.so.20`, owns all FFI, blocking calls, liblouis
   translation, BrlAPI reading/writing and soft reconnect. The client implements the new
   `BrailleOut` trait, spawns the helper on demand, keeps only the latest presentation/config
   (non-blocking), enforces hard deadlines by killing and restarting its own child on stall, and
   forwards keys/routes/state/notices. The static-musl daemon stays free of C libraries; the
   helper is an optional bundled sidecar (Q-B4).
3. **Translation is client-side in the helper via liblouis** (`lou_translate` with `dotsIO` plus
   `outputPos`/`inputPos`/`cursorPos`), because BrlAPI's server-side write is one-to-one (P-2).
   Tables come from liblouis data (`liblouis-data`), not from brltty's screen-reader tables.
4. **One presentation source:** the Reader builds a `BraillePresentation` from the same `PresIr`
   or review/browse line model that speech uses, always from `PresIr::redacted()` or masked line
   text. `gorca-present::render_braille` shares the renderer and adds only the catalog
   abbreviation table for `verbosity = "brief"` (invariant IH-5/B-2). Sources: focus, focus
   ancestor/window, change, review (line/object), browse (line/quick-nav), chooser, prompt,
   info/where-am-I, notices (flash).
5. **Braille never blocks the Reader or speech (R3):** the Reader emits
   `ReaderEffect::Braille(BrailleEffect::{Show, Configure, Ctl})`; `BrailleOut` calls are
   non-blocking and bounded; there is no lock shared with the speech lane and no awaits in the
   Reader. Presentations are built only when the service reports `Ready` (one atomic load);
   `Ready` triggers a re-presentation of the last presentation, so a late display or reconnect
   populates immediately with zero cost on the 0-display path.
6. **Routing keys are positional events, not chords:** the helper resolves a 0-based display cell
   against the current frame to a `CellRoute` (`Caret{node,offset}`, `Review{line,offset}`,
   `Browse{doc,offset}`, `Fixed{node,offset}`, or `None`); the input lane advances the epoch (K-3)
   and forwards it; the Reader validates the `PresentId` and mode, moves the caret (ADR-0007
   `TextOp::SetCaret`) or review/browse cursor optimistically, and re-brailles. Secret,
   withheld, status and stale cells are refused. Chooser/prompt routing is a no-op in M10.
7. **Braille keys are merged into the ADR-0005 keymap** as chords with the `brl+<key>` syntax
   (new virtual `Modifiers::BRAILLE` bit and `KeyRef::Brl(BrailleKey)`); they never produce Mutter
   grabs. Display keys execute ordinary commands and may produce their normal speech. Seven new
   `CoreCmd`s (`braille.pan_left`, `braille.pan_right`, `braille.pan_left_half`,
   `braille.pan_right_half`, `braille.pan_left_cell`, `braille.pan_right_cell`,
   `braille.refresh`). Defaults are shipped in one shared braille preset; per-display-driver
   bindings are data layers `[keymap."brl:<driver>".<ctx>]` (user > shipped > general).
   BrlAPI key acceptance is explicit and never `acceptAllKeys` (§8.3): after `ignoreAllKeys`,
   only the exact basic command codes plus routing blocks (if enabled) are accepted, and with
   `extended_keys = true` the exact `HELP`/`INFO`/`PREFMENU` commands and `fn1..fn12` are added;
   other extended keys remain with brltty.
8. **Status cells are gorca-rendered text-area cells**, because BrlAPI 0.8.6 has no status API
   (P-3): 1 or 2 reserved columns (left = mode letter, right = priority flag: withheld, flash,
   selection, overflow), default off. Hardware status cells remain brltty's business.
9. **Dots and indicators:** `dots = "auto"|"6"|"8"` with `auto` from `DEVICE_CELL_SIZE`.
   8-dot: cursor overlay styles (`dots78` default, `dot7`, `dot8`), selection adds dot 7;
   `blink` and 6-dot use the BrlAPI server cursor (`CursorOut::Server`) instead of overlays.
   Capitals come from the table, never invented; on 6-dot a computer request falls back to the
   6-dot literary table.
10. **Secret handling is fail-closed at the braille boundary:** only `Redacted`/masked text enters
    braille; secret fields render as the catalog marker `braille-hidden`; whole-secret
    presentations (X-5, X-6, X-10, sensitive snapshots) have no node/region content, no span and
    no route; secret terminal/review lines use the marker; the helper, cache, logs, explain and
    diagnostics never contain secret text. Braille adds no perception-policy filter: PR-0 is
    unchanged.
11. **Reconnect and supervision state machine:** helper link states `Disabled`, `Unavailable`,
    `Disconnected`, `Connecting`, `Ready`, `Lost`; backoff 50 ms doubling to 500 ms, reset on
    Ready; redraw of the last presentation on Ready; loss/restore announcements only after a 2 s
    grace, gated by `report.braille`; client watchdog deadlines (Hello 300 ms, Shown 100 ms while
    Ready, Ping/Pong 1 s) enforced by killing/restarting the recorded child PID, plus the
    helper's own watchdog (`shutdown(fd)` at 200 ms, `_exit(75)` at 1500 ms; §8.2). Meets B3
    (reconnect <= 2 s) and isolates C library crashes/stalls from the daemon.
12. **Settings `[braille]`:** 13 keys plus `report.braille` (schema 8, migration 7 -> 8, every
    key Live; defaults and scopes in §9). Table override grammar, validation and fallback are
    specified; `gorca-config` stays a pure crate.
13. **i18n:** new `braille.msg` with `br-<key>` abbreviations generated into
    `MsgId::braille_abbrev`, markers, command help, notices and settings labels, en+ru; default
    `braille.verbosity = "brief"`. PR-7 and PR-11 apply from the first slice.
14. **Testing and slices:** pure unit/property tests, liblouis golden corpus pinned to 3.33.0,
    a protocol test double for core tests, a private-session brltty `vr` virtual-display harness
    (own network/mount namespace, never live `/var/lib/BrlAPI`), B1–B3 measurements on a quiet
    host, and a real-display checklist. Slices 0.4a–0.4d in §15.

## 3. Crate boundaries and workspace rules

### 3.1 `gorca-braille` (pure)

Location `crates/gorca-braille/`. No tokio, no threads, no I/O, no FFI, no `gorca-core`/connector
types. Dependencies: `gorca-model` (`NodeKey`, `DocId`, `Epoch`), `smallvec`, `thiserror`.
Modules:

| Module | Content |
|---|---|
| `cell` | `Cell(u8)` ISO/TR 11548-1: bit 0 dot 1 ... bit 7 dot 8; `DOT1..DOT8`; `DOTS_6_MASK = 0x3F`; blank = 0; dot-9+ bits from liblouis are truncated and counted (`dots_overflow`). |
| `present` | `PresentId(u64)`, `PresentKind`, `BraillePresentation`, `Region`, `RouteMap`, `RouteDest`, `CellRoute`, `Anchor`, `Selection`, `LangTag`. |
| `config` | `BrailleConfig` and enums shared with `gorca-config`/helper (`ComputerBraille`, `DotsPolicy`, `CursorStyle`, `StatusCells`, `BrailleVerbosity`). |
| `tables` | `TableRegistry` (verified ru/en entries, §5.1), `TablePolicy`, `BrailleKind`, `TableChoice`, override grammar parsing and validation (pure, no liblouis calls). |
| `keys` | `BrailleKey` canonical key names and `FromStr`/`as_str`; `PanDir`, `PanStep`, `BrailleControl`. |
| `translate` | `TranslateJob`, `TranslateFlags`, `TranslateOut`, `TranslatedRegion`, `TranslatedPresentation`, `Translator` trait (implemented in the helper; a fake in tests). |
| `layout` | Pure layout: join regions, apply cursor/selection masks or server cursor, reserve status cells, wrap rows, pan/follow rules, route resolution -> `Frame`. |
| `state` | Pure transition functions for the link state machine, flash timer and frame scheduling; exhaustive enums with no wildcard arms. |
| `proto` | Helper protocol codec: version, bounded frame encode/decode, `ClientMsg`/`HelperMsg` wire forms, limits (no I/O; works on `Read`/`Write` or slices). |

Public DTOs (final shapes; `#[non_exhaustive]` where extensible):

```rust
pub struct PresentId(pub u64);

pub enum PresentKind { Focus, Change, Review, Browse, Chooser, Prompt, Info, Notice }

pub struct BraillePresentation {
    pub id: PresentId,
    pub epoch: Epoch,
    pub kind: PresentKind,
    /// Ordered regions; joined with one blank cell unless Join::None.
    pub regions: SmallVec<[Region; 4]>,
    pub cursor: Option<Anchor>,          // region index + scalar offset in region.text
    pub selection: Option<Selection>,    // region index + scalar range [start, end)
    pub withheld: bool,                  // whole-secret marker: no content, no routes
    pub flash: bool,                     // show 2 s, then restore previous frame
    pub ui_lang: LangTag,                // catalog / status language ("en", "ru")
}

pub struct Region {
    pub text: Arc<str>,                  // redacted rendered text, source scalars
    pub lang: Option<LangTag>,           // content language; None = ui_lang
    pub style: StyleHint,                // Auto | Literary | Computer
    pub join: Join,                      // Space (default) | None
    pub route: RouteMap,
}

pub enum StyleHint { Auto, Literary, Computer }
pub enum Join { Space, None }

pub struct Anchor { pub region: u8, pub offset: u32 }
pub struct Selection { pub region: u8, pub start: u32, pub end: u32 }

#[derive(Default)]
pub struct RouteMap { spans: SmallVec<[RouteSpan; 8]> }
pub struct RouteSpan { pub src: core::ops::Range<u32>, pub dest: RouteDest, pub base: u32 }

pub enum RouteDest {
    None,
    /// dest offset = base + (scalar - src.start) in `node`'s flat text (caret routing)
    Linear { node: NodeKey },
    /// dest flat offset = base + (scalar - src.start)
    Browse { doc: DocId },
    /// dest scalar offset in review line `line` = base + (scalar - src.start);
    /// the Reader resolves it through LineModel::zone_at
    ReviewLine { line: u32 },
    /// whole span routes to one (node, offset) (object review, fixed targets)
    Fixed { node: NodeKey, offset: u32 },
}

pub enum CellRoute {
    None,
    Caret { node: NodeKey, offset: u32 },
    Review { line: u32, offset: u32 },
    Browse { doc: DocId, offset: u32 },
    Fixed { node: NodeKey, offset: u32 },
}
```

`BraillePresentation::withheld(lang)` builds the single-region marker presentation used for
whole-secret content: region text is the caller-supplied catalog string (`braille-hidden`),
`route` empty, `cursor`/`selection` none, `withheld = true`. The pure crate never looks up
catalog text itself; the core supplies the localized marker.

Layout output:

```rust
pub struct DisplayInfo { pub cols: u16, pub rows: u16, pub cell_dots: u8 }

pub enum CursorOut {
    None,
    Overlay { cell: u16, mask: u8 },   // OR mask (dots 7/8) on a content cell
    Server { cell: u16 },              // 0-based display cell; helper writes cursor = cell + 1
}

pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,              // row-major cols * rows, includes status cells
    pub cursor: CursorOut,
    pub routes: Vec<CellRoute>,        // cols * rows; status/padding/off-window -> None
    pub content_len: u32,              // logical content cells (after joins)
    pub window: u32,                   // first logical content cell shown
}

pub struct Viewport { pub start: u32 }

pub fn layout(
    translated: &TranslatedPresentation,
    viewport: &Viewport,
    display: &DisplayInfo,
    policy: &LayoutPolicy,             // effective dots, cursor style, status cells, configured cols
    ui_lang: &LangTag,
) -> Frame;
```

`TranslatedRegion` carries `cells: Vec<Cell>`, `cell_src: Vec<u32>` (per output cell: source
scalar offset, from liblouis `inputPos`), `src_len: u32`, and the region's `RouteMap`/`Join`.
`TranslatedPresentation` caches the translated regions so panning, cursor moves and selection
changes only re-run `layout` (microseconds), never translation.

### 3.2 `gorca-braille-brlapi` (concrete backend: client + helper)

Same package, two artifacts:

- **Library (daemon side, safe Rust):** `BrailleService` implements `gorca_output_api::BrailleOut`,
  owns the child process, the latest-wins presentation/config mailbox, timers, the hard-deadline
  watchdog, key/route/state/notice forwarding. No FFI, no unsafe.
- **Binary `gorca-braille-helper`** (`src/bin/gorca-braille-helper.rs` + `src/helper/`): host
  glibc binary; the only place with `unsafe` (dlopen/dlsym, file-descriptor shutdown) and C
  ABI types. It links no `-dev` library at build time: it `dlopen`s `libbrlapi.so.0.8`
  (fallback `libbrlapi.so.0`) and `liblouis.so.20` (fallback `liblouis.so`) at runtime, checks
  versions with `brlapi_getLibraryVersion`/`lou_version`/`lou_charSize`, and reports
  `Unavailable` when either is missing or the ABI is unsupported. Dependency set: `libc`,
  `gorca-braille`, `gorca-model`. No tokio required in the helper (std threads + channels).
- `gorca-braille` is the shared data/policy/codec layer; the helper and client share it with no
  duplicated types.
- Build/release: the daemon's portable musl build never compiles or links the helper. Release
  packaging builds `cargo build --release -p gorca-braille-brlapi --bin gorca-braille-helper`
  for the host glibc target and installs it as a sibling sidecar
  (`libexec/gorca/gorca-braille-helper`, found via `GORCA_BRAILLE_HELPER`, next to the daemon,
  or `../libexec/gorca/gorca-braille-helper`); the self-hosted installer and the bundle scripts
  add it in slice 0.4d. If the sidecar is missing, braille is `Unavailable` and everything else
  runs unchanged.

### 3.3 `gorca-output-api`, core and daemon

- `gorca-output-api/src/braille.rs` replaces the synchronous stub with the non-blocking
  `BrailleOut` trait and re-exports the DTOs from `gorca-braille` (core depends on
  `gorca-braille` directly too; both are neutral). `BrailleCaps`/`BrailleRegion`/`BrailleError`/
  `BrailleBackend` are deleted (no legacy wrapper; ADR-0022 no-legacy rule).
- `gorca-output-api` depends on `gorca-braille`; `gorca-core` depends on `gorca-braille`,
  `gorca-present` gains `render_braille` (and depends on `gorca-braille` + `gorca-i18n`);
  `gorca-input-api` gains `BrailleKey` usage from `gorca-braille` (re-exported), `Modifiers::BRAILLE`,
  `KeyRef::Brl`, `BrailleRouteEvent`, `KeyClass::BrailleRoute`, `BrailleInput`.
- `gorca-daemon` adds one additive `wire_braille` in `wire.rs`: builds `BrailleService` with the
  helper path, bridges `BrailleInput` to the input lane and `BrailleMsg` to the Reader inbox;
  `Core::with_braille(Arc<dyn BrailleOut>)`.
- Workspace/`xtask`: `Cargo.toml` workspace members/deps add `gorca-braille`; `xtask/src/deps.rs`
  adds `gorca-braille` to `NEUTRAL` and `TOKIO_FREE` (rule 1/4); `gorca-braille-brlapi` stays in
  `CONCRETE` (rule 3: only the daemon wires it). `gorca-braille` is not MODEL_ONLY (it needs
  `smallvec`/`thiserror`), so rule 13 is untouched. `xtask/src/legacyrule.rs` adds
  `crates/gorca-braille/` to `CONSUMERS` so the legacy bans cover it from day one.
- ADR-0001 §11 rule 6 is amended: `unsafe_code` is allowed per module in
  `gorca-braille-brlapi` only for `src/helper/ffi.rs` (dlopen/dlsym and `shutdown`) and
  `src/helper/brlapi.rs`/`louis.rs` (calling the loaded symbols), each with file-level
  `#![allow(unsafe_code)]` and a `// SAFETY:` comment on every block; the library half and
  `gorca-braille` stay `deny`.

## 4. Cell model, regions, layout, indicators and status cells

### 4.1 Cells and dots

- A `Cell` is one ISO/TR 11548-1 byte: bit 0 dot 1, bit 1 dot 2, ..., bit 7 dot 8. This is the same
  numbering as liblouis `LOU_DOT_*` and `brlapi_writeDots`, so no conversion exists on the hot
  path.
- Effective dots: `auto` takes `DEVICE_CELL_SIZE` when the display is Ready (6 or 8; anything
  else -> 8 with one diagnostic), `6` or `8` force it. On effective 6, every produced cell is
  masked with `0x3F` and overlays are disabled. When `dots = "8"` is forced on a 6-dot device the
  bits 7/8 are simply not shown by hardware; this is documented, not silently replaced.
- Capitals: encoded by the table (literary cap sign cells; `ru.ctb` dot 7 for Cyrillic capitals,
  dot 8/7+8 for Latin; `en-us-comp8.ctb` dot 7). gorca never adds its own capital sign.

### 4.2 Regions and joining

- A presentation is an ordered list of regions, usually one per rendered field or line. Each
  region is translated separately with its own language and style, so mixed Russian/English
  content switches tables at field boundaries. Contractions never span regions.
- `Join::Space` inserts one blank cell (`Cell(0)`) between regions (translation of a space is
  blank; the separator is inserted by layout, not translated); `Join::None` concatenates.
- Region text is capped at `MAX_REGION_SCALARS = 4096` scalars and a presentation at 8 regions /
  `MAX_PRESENT_SCALARS = 8192` scalars; upstream line caps (`LINE_CAP = 2048` in browse/review)
  already stay below this. Excess is truncated at a scalar boundary and counted
  (`present_truncated`); it never allocates unbounded.

### 4.3 Viewport, panning and cursor follow

Let `W = display.cols - reserved_status_cols` (content columns), `H = display.rows`, page
`P = W * H`. Logical content is the concatenation of translated regions plus join blanks. A
displayed content cell `j` (row-major inside the content area) shows logical cell `window + j`
or blank if past `content_len`.

- Page pan (`braille.pan_left`/`right`) shifts by `P`; half pan by `max(1, P / 2)`; cell pan by
  1. `max_start = content_len.saturating_sub(P)`; clamped to `[0, max_start]`. Peeking past the
  last page is not allowed (the last page stays full when content is longer than a page).
- A new `PresentId` resets the viewport to `0`, then applies cursor follow: if the cursor cell
  `c` is outside `[0, P)`, `window = min(c.saturating_sub(P / 2), max_start)` (centres the
  cursor on the first page view). This makes a new line or focus start at its left edge unless
  the caret is further in.
- A cursor change within the same presentation (the Reader re-presents with a new `PresentId`
  but identical region text; the helper reuses cached translations) uses minimal scroll: if
  `c < window`, `window = c`; if `c >= window + P`, `window = c + 1 - P`; then clamp. Existing
  `window` is preserved while the cursor remains visible.
- `layout` clamps all arithmetic with `u32` saturating operations; `window` and every route index
  are checked against `content_len` before use.

### 4.4 Cursor and selection indicators

Cursor anchor/cursor cell: the region scalar anchor is converted to a translated cell through
`src_cell` (input scalar -> output cell, from liblouis `outputPos`; an anchor inside a contraction
maps to the contraction's first cell; an anchor at `src_len` maps to the last cell when the
region is non-empty, else no cursor). Destination cells are content cells of the current window;
if the cursor is off-window no overlay/server cursor is set.

| Cursor style | Effective 8-dot | Effective 6-dot |
|---|---|---|
| `dots78` (default) | OR `0xC0` on the cursor cell (`CursorOut::Overlay`) | falls back to `blink` (server cursor) |
| `dot7` | OR `0x40` | falls back to `blink` |
| `dot8` | OR `0x80` | falls back to `blink` |
| `blink` | `CursorOut::Server { cell }` (BrlAPI cursor), no overlay | `CursorOut::Server { cell }` |
| `off` | no cursor | no cursor |

- Selection (when `presentation.selection` is set): content cells covered by the selection get
  dot 7 (`0x40`) OR-ed **before** the cursor mask, so the default cursor cell in a selection is
  `0xC0`. On effective 6-dot no selection mask is drawn; status cell `s` reports it if status
  cells are on.
- Overlays may share bits with table dots 7/8 (e.g. capitals); this is accepted and documented:
  the cursor is also identifiable by the server cursor or position and selection by its range.
- The helper writes the cursor overlay inside `cells` via `brlapi_writeDots`; only
  `CursorOut::Server` needs the wide write with `cursor = cell + 1` (§8.4).

### 4.5 Status cells

BrlAPI 0.8.6 has no status area (P-3). gorca therefore reserves status columns from the text
area:

- `status_cells = off | left | right | both`, default `off`. Reserved columns = 0, 1, 1, 2. The
  same glyph is placed at the reserved column(s) on every row; content uses the remaining `W`
  columns. If `W < 8`, status cells are suppressed for that display size (counted once) so a
  narrow display remains usable.
- Left cell = mode letter (BRF letters, dots 1–6 only): Focus `f`, Browse `b`, Review `r`,
  Chooser `c`, Prompt `p`, PassThrough `t`, InputHelp `h`. For a Notice flash or withheld
  presentation the mode glyph remains the Reader's current mode passed in the layout policy.
- Right cell = one flag by priority: whole-secret withheld `x`; flash active `m`; selection `s`;
  content continues right `>`; content continues left `<`; else blank. (Both overflows -> `>`.)
  A hidden route map on status cells is always `CellRoute::None`.
- Exact BRF dot masks are constants in `gorca-braille::layout` with unit tests against the BRF
  letter table; no literal words are involved (PR-7 does not apply to dot patterns).

### 4.6 Flash presentation

- A presentation with `flash = true` (notices, confirmations, incoming notifications) is written
  and a 2000 ms timer is armed; when it fires while the flash is still current, the helper
  restores the previous frame (translated regions are cached; no translation needed). A newer
  presentation cancels the flash and becomes the new previous. A newer flash replaces the current
  flash and restarts the timer. Pan/routing on a flash presentation are ignored; display keys
  that produce a new presentation cancel it as usual.
- If the display is lost during a flash, the flash state and remaining timer stay in the helper;
  on Ready the current state (flash if unexpired, else previous) is redrawn. Flash duration is
  fixed at 2 s in M10 (Q-B7).

## 5. Translation: tables, policy, liblouis and mapping

### 5.1 Table registry (verified, P-8)

`gorca-braille::tables` holds a static registry, keyed by lower-case primary language subtag:

| Language | Literary | Computer | Contracted literary (opt-in) |
|---|---|---|---|
| `ru` | `ru-litbrl.ctb` | `ru.ctb` | `ru-ru-g1.ctb` |
| `en` | `en-us-g1.ctb` | `en-us-comp8.ctb` | `en-us-g2.ctb` (also available via override: `en-ueb-g1.ctb`, `en-ueb-g2.ctb`, `en-GB-g2.ctb`) |
| other | fallback: UI language entry, then `en` | same | — |

- The default English literary table is uncontracted (`en-us-g1.ctb`); contracted (`en-us-g2.ctb`)
  is opt-in via `braille.table` (plan: "contracted English optional"; Q-B1).
- `ru-compbrl.ctb` is deliberately not in the registry (P-8); users may still request it through
  `braille.table` if they want it, after `lou_checkTable` validates it.
- On effective 6-dot, a `Computer` request resolves to the language's literary 6-dot table
  (`ru-litbrl.ctb`, `en-us-g1.ctb`), because `ru.ctb`/`en-us-comp8.ctb` use dots 7/8 for
  capitals and Latin; this fallback is counted (`table_dots_fallback`).
- `LangTag` resolution: exact tag (BCP-47, lowercase) -> primary subtag -> UI language ->
  `en`. Unknown tags never fail. UI-generated words (catalog messages, status mode letters)
  follow the UI language; content words follow `Field.lang`/the speech language segmentation, so
  braille switches tables wherever speech switches language.

`TablePolicy` fields: `ui_lang`, `overrides: BTreeMap<String, String>` (per primary language,
literary), `computer: ComputerBraille`, `dots: DotsMode`.

`resolve(lang, style_hint, source_kind)` selects kind:
- `StyleHint::Computer` -> Computer; `StyleHint::Literary` -> Literary;
- `StyleHint::Auto`: terminal content, editable text/caret line, and `FieldKind::TEXT`/`VALUE` of
  a text entry use Computer when `computer_braille = "auto"`; prose, UI words, browse lines,
  lists, menus, review prose and object presentations use Literary;
- `computer_braille = "always"` forces Computer except on 6-dot fallback; `"never"` forces
  Literary everywhere (contracted if the configured table is contracted).
- `braille.table` override: `"auto"` or comma-separated `lang=table` assignments; a bare `table`
  is shorthand for `ui_lang=table`. Syntax validation in `gorca-braille`: ASCII letters, digits,
  `.`, `_`, `-` only, no `/`, `\`, `..`, no whitespace, length <= 64; unknown/malformed entries
  are config diagnostics and ignored. Semantic validation (`lou_checkTable`) happens in the
  helper; an invalid override keeps the previous working table and emits one
  `TableFallback` notice.

### 5.2 Translation unit and mode flags

- One translation call per region text (bounded by `MAX_REGION_SCALARS`; no word is ever split
  across a translation unit, so contractions and numbers are stable across panning and caching).
  A region longer than the per-call cap is split at a whitespace boundary into chunks, each
  translated independently; the final word longer than the cap is split at the scalar cap and
  counted (`long_word_split`). Chunk inputs to liblouis are capped at 4096 widechar units.
- Flags passed to `lou_translate`: `dotsIO` always; `compbrlAtCursor` when the region has a
  cursor, the chosen table is contracted (Literary) and the cursor is not in a computer region;
  `noContractions` never (tables decide); `noUndefined` not set (tables render unknown chars
  per their rules; `?` is preferable to silence). `ucBrl` is not needed because `dotsIO`
  returns masks directly.
- Output conversion: each widechar `w` with `w & 0x8000 != 0` yields `Cell((w & 0xFF) as u8)`;
  bits 8..14 (dots 9–15) set -> truncated and counted (never used by the registry tables). A
  widechar without `0x8000` is a table error for that region: the helper falls back to the
  region's next table choice, then withholds the region with the marker and counts
  (`translate_bad_output`).
- Input encoding: scalars are encoded as UTF-32 widechars when `lou_charSize() == 4` (Debian
  3.33) or UTF-16 units when 2; in the UTF-16 case `outputPos`/`inputPos`/`cursorPos` indices
  are converted from units to scalar indices, rejecting surrogate splits as a mapping error.
- Positions: call `lou_translate` with all three arrays (`outputPos` length inlen,
  `inputPos` length outlen, `cursorPos` input or 0). Validate: `inputPos[i]` within `0..=src_len`
  and non-decreasing with a step of 0 or 1 when the table is uncontracted (contracted tables may
  jump forward, never backward); `outputPos[j]` within `0..=out_len`. On any violation or
  out-of-range value, drop the position mapping for that region (`cell_src`/`src_cell` empty,
  routing disabled for it) but keep the cells; count `map_invalid`. Golden tests assert exact
  arrays on the corpus.
- Cache (helper, per process): LRU keyed by `(table, flags, text)` of bounded size (256 entries,
  total translated cells <= 64k); secret text never reaches the cache because secret content is
  withheld before translation; the redacted marker string is harmless and cacheable. Panning and
  cursor/selection re-layouts use the cached `TranslatedPresentation`; a table/config change
  clears the cache (or changes the key).

### 5.3 What "contraction/expansion rules" means here

- Contractions are a property of the selected literary table (e.g. `en-us-g2.ctb`,
  `ru-ru-g1.ctb`); auto mode uses uncontracted computer tables in editable fields and terminals
  (so typed text, code and identifiers are unambiguous) and literary prose elsewhere.
- Expansion around the cursor uses liblouis `compbrlAtCursor` when a contracted literary table is
  in force; the cursor's output cell comes from `cursorPos`.
- Braille verbosity abbreviations (§11) are a separate catalog-level word shortening applied
  before translation; they never alter values, names or positions.
- Braille **input** (back-translation, contracted typing) is out of M10 scope (phase-3 §10 lists
  it later); display keys and routing only.

## 6. Pipeline integration (Reader, speech independence, routing)

### 6.1 `BrailleOut` and Reader effects

`gorca-output-api/src/braille.rs`:

```rust
pub trait BrailleOut: Send + Sync + 'static {
    /// Latest presentation wins. Never blocks; on overflow the oldest queued presentation is
    /// dropped and counted.
    fn show(&self, presentation: Arc<BraillePresentation>);
    /// Latest configuration wins. Never blocks.
    fn configure(&self, config: Arc<BrailleConfig>);
    /// Pan/refresh; never blocks, never advances the epoch.
    fn control(&self, cmd: BrailleControl);
    /// Cheap atomic snapshot, one load on the Reader path.
    fn link(&self) -> BrailleLink;
}

pub enum BrailleLink {
    Disabled,
    Unavailable,
    Waiting,                  // helper enabled, not yet Ready (connecting/disconnected)
    Ready(Arc<ReadyInfo>),    // cols, rows, cell_dots, driver, model
    Lost,
}

pub enum BrailleControl { Pan { dir: PanDir, step: PanStep }, Refresh }
pub enum PanDir { Left, Right }
pub enum PanStep { Page, Half, Cell }
```

In `gorca-core`:

```rust
pub enum ReaderEffect {
    // ... existing arms ...
    Braille(BrailleEffect),
}
pub enum BrailleEffect {
    Show(Arc<BraillePresentation>),
    Configure(Arc<BrailleConfig>),
    Ctl(BrailleControl),
}
pub enum BrailleMsg {           // new ReaderSenders.braille channel -> ReaderInbox
    State(BrailleLink),
    Notice(BrailleNotice),      // DisplayLost, DisplayConnected, Unavailable, TableFallback
}
```

- The runtime applies `BrailleEffect` by calling `shared.braille.show/configure/control`
  (`runtime.rs` next to `Speak`/`Cue`); no await, no lock held, no allocation on the speech path.
  `Core::with_braille(Arc<dyn BrailleOut>)` mirrors `with_speech`/`with_cues`
  (`runtime.rs:525-540`). The daemon's `wire_braille` spawns the service and forwards its events:
  keys -> input lane `BrailleInput`, routes -> input lane (epoch) -> Reader
  `KeyClass::BrailleRoute`, state/notices -> `ReaderSenders.braille`.
- `ReaderInbox` gets a `braille` receiver; `next()`/`poll()` check it after `key`/`control` (so a
  focus or mode message is never delayed behind a braille state event). The braille channel is
  bounded at 64 and uses try-send from the service; a full channel drops state duplicates and
  counts (`braille_msg_dropped`).
- Reader-only braille state: effective `BrailleSettings` (gates `enabled`, `focus`, `change`,
  `verbosity`, `flash`, `report.braille`), next `PresentId`, last built presentation
  `Option<(PresentId, Arc<BraillePresentation>)>`, and `link`. On `BrailleMsg::State(Ready|Lost)`
  the Reader updates `link`; on transition into Ready it re-emits `Show(last)` so the display
  repopulates without a new event. When `link` is not Ready, presentation building is skipped
  (one atomic check) -> no-display overhead is a load and a branch.
- On settings changes the Reader emits `Configure(cfg)` and, if Ready, rebuilds and re-emits the
  current presentation (needed for verbosity/abbreviation, table, status/cursor layout). The
  service also re-sends the last presentation to any freshly spawned/reconnected helper.

### 6.2 Presentation sources (what feeds braille)

Every braille presentation is derived from the same source as the corresponding speech
presentation; no braille-only composer exists (IH-5, B-2).

| Source | Trigger / origin | Braille content | Gates |
|---|---|---|---|
| Focus | focus presentation (`PresentContext::Focus`, reason Focus/FocusAncestor/Window) | `render_braille(ir.redacted(), ctx)`; regions per field; cursor in the text/value field when the node is editable and the caret is inside its span; route `Linear` for `TEXT`/`VALUE` spans | `braille.focus` |
| Change | `Reason::Change` presentation of the focused node | same rendering; brief; shown immediately (not flash) | `braille.change` |
| Text/caret | focused editable text line from the text layer (`TextState`/caret fetch, ADR-0007), emitted on caret/text changes and typing echo updates | one region with the current line text (masked if secret), cursor at caret, selection if any; route `Linear { node }` with base = line start | `braille.focus` (typing/caret is part of focus) |
| Review | review line/zone/object presentation (ADR-0006/0035) | line source: `LineModel` line text via the same masked text as speech; one region `RouteDest::ReviewLine { line }`; cursor from review position; selection; object kind: redacted object IR with `Fixed`/`Linear` routes as available | always when enabled |
| Browse | browse line / quick-nav item presentation (ADR-0004/M7, ADR-0022) | line text from `speakable::text_in` (secret nodes masked in place) with `RouteDest::Browse { doc }` base = line flat start and `CellRoute::Browse`; cursor = browse cursor; selection; quick-nav item uses its redacted PresIr with `Fixed` or `Browse` route | always when enabled (browse active) |
| Chooser | `Mode::Chooser` open/filter/move (ADR-0034) | `ListPresentation` PresIr redacted rendered by `render_braille` (title/filter, current item, position), regions joined by space; route `None` (M10) | always when enabled |
| Prompt | `Mode::Prompt` open/typing/cursor move | prompt label + buffer as regions; cursor anchor = prompt cursor; route `None` (Q-B10) | always when enabled |
| Info / where-am-I | `info.where_am_i`, `info.window_title`, `info.time_date`, `review.where` etc. | their composed PresIr redacted (same words as speech, abbreviated under brief if role/state) | always when enabled |
| Notices / confirmations | speech outputs created with `Prio::Message` or `Prio::Notification` (includes battery, settings confirmations, extension notices, incoming notifications, display/table notices) and `Reason::Notice` | redacted PresIr rendered; `flash = true`; shown only if `braille.flash` | `braille.flash` |
| Withheld | any whole-secret presentation (X-5 app, X-6 dialog, X-10 private window, sensitive snapshot, secret review/browse line/doc) | `BraillePresentation::withheld(ui_lang)` reading catalog `braille-hidden`; no title/name/node/span/route; shown as content (not flash) and never flash-restored content | always (fail-closed) |

Explicitly **not** sent to braille: speech-only typed-echo letters (the caret line presentation
already shows the context), say-all speech chunks (the review/browse line movement is shown when
it happens; following say-all on braille is deferred), cues, voice previews, and any output whose
source is a plugin speech call without a presentation. `speech.stop` does not clear or alter the
braille display; panning/refresh never stop or change speech.

### 6.3 `render_braille` and the shared presentation pipeline

`gorca-present` adds:

```rust
pub struct BrailleRenderCtx<'a> {
    pub ui_lang: &'a str,        // "en" / "ru"
    pub verbosity: BrailleVerbosity,
    pub node: NodeKey,
    pub style: StyleHint,        // default hint (terminal/field -> Computer, else Auto)
    pub caret: Option<u32>,      // scalar offset in `node` flat text (editable line/value)
    pub selection: Option<(u32, u32)>,
}

pub struct BrailleRendered {
    pub regions: SmallVec<[gorca_braille::Region; 6]>,
    pub cursor: Option<gorca_braille::Anchor>,
    pub selection: Option<gorca_braille::Selection>,
    pub withheld: bool,
}

pub fn render_braille(ir: &Redacted, ctx: &BrailleRenderCtx<'_>) -> BrailleRendered;
```

- `render_braille` walks the same fields in the same order as `render`/`render_fields`, resolving
  the same catalog messages and extension text, and emits one region per field (Join::Space).
  It never sees an unredacted `PresIr` by type. If `ir.flags` contains `IrFlags::SECRET` the
  caller must not call `render_braille` for content; it builds the withheld presentation instead
  (the function also returns `withheld = true` defensively with an empty/marker region when
  called on such an IR).
- Brief verbosity: for `FieldKind::ROLE` and `FieldKind::STATE` whose content is a catalog
  message, use `MsgId::braille_abbrev()` when present (generated from `br-*` keys), else the full
  word. Names, values, descriptions, text and numbers are never abbreviated. With
  `verbosity = "full"` the rendered words equal speech exactly (tested).
- Routing spans: for `FieldKind::TEXT` and `FieldKind::VALUE` with `Field.span` and non-empty
  content, add a `RouteSpan { src: 0..text_scalar_len, dest: Linear { node: ir.node }, base:
  span.start }`; spans of secret fields are `None` after redaction, so no route exists. If the
  rendered content length does not equal `span.end - span.start` (capped/truncated or substituted
  text), the span is still emitted only if the prefix matches the field's start; otherwise no
  route (`route_map_mismatch` counter). Caret: when `ctx.caret` lies inside [span.start,
  span.end) and the value region text begins at span.start, cursor = (region, caret - span.start);
  otherwise cursor None.
- Secret value field: `FieldFlags::SECRET` after redaction has empty content; `render_braille`
  emits the region text from catalog `braille-hidden` (localized) with no route and no cursor
  mapping, and `route = None`. The field name/role around it remain normal (unless the whole IR
  is secret).
- The helper/backend never receives `PresIr` or `Token`; the contract boundary is
  `BraillePresentation` built by the Reader after `render_braille`/line builders.

### 6.4 Reader routing handlers

Flow: helper `Route { present, hit, at }` -> client -> input lane (`BrailleInput::Route`) ->
epoch advance (K-3, like a command key; dropped in InputHelp) -> `KeyIntent { class:
KeyClass::BrailleRoute(BrailleRouteEvent { present, hit, at }), epoch }` -> Reader.

Reader handling (all in the Reader lane, no awaits):

1. If `present != self.braille.last_present_id`, the route is for a superseded frame: count
   `route_stale` and ignore (no speech, no cursor move).
2. If `hit == CellRoute::None` or the presentation is withheld/flash: count `route_denied`, no-op.
3. Dispatch by current mode:
   - **Focus**: `CellRoute::Caret { node, offset }` -> if `node` is the focused node and it is a
     text/editable node, update the caret optimistically in the text state and emit the ADR-0007
     `TextOp::SetCaret { node, offset }` (ITEXT/Interactive deadline); immediately re-braille the
     caret line at the new offset (cache hit, layout only) so B2's gorca-side end is met before
     app IPC; the confirming `TextMsg::Caret` (or a disagreement) later corrects the display.
     `CellRoute::Fixed { node, offset }` on a non-editable presentation focuses the node (normal
     focus move) if it is a focusable object, else no-op. `Review`/`Browse` targets in Focus mode
     are handled only when the currently shown presentation is a review/browse one (Reader knows
     the last presentation kind) -> switch to that mode as below.
   - **Review**: `CellRoute::Review { line, offset }` -> `zone_at(line, offset)` (or the line
     position if no zone) -> set `ReviewCursor`/`ReviewPos`, re-present the review line (and let
     the normal review path speak the moved character/zone as its existing command would; see
     below). `Fixed`/`Linear` from an object review presentation -> move the review cursor to
     that node/offset. `Browse` target: switch to browse cursor if the doc is active.
   - **Browse**: `CellRoute::Browse { doc, offset }` -> if `doc` is the active document, move the
     `WebCursor` to `offset` (same path as `browse.cursor_*`/pointer hit: update node/local
     offset, selection anchor cleared unless Shift semantics are added later), do not activate
     links; re-present the browse line with cursor at the offset. `Caret` target while browse
     mode is active on an editable node: routing moves the browse cursor to the offset only and
     never moves the app caret (Enter activates or enters editing as usual).
   - **Chooser / Prompt**: `None` (ignored, counted; Q-B10 defers prompt-caret routing).
4. Speech on routing: routing is a cursor move and may speak through the normal path for that
   move (review character/zone, caret echo) subject to existing echo/verbosity settings; if the
   mode handler has nothing to say it remains silent. Routing never queues braille work on the
   speech lane.
5. Route resolution for `Review` lines uses offsets into the presented line text; the Reader
   clamps to line length and ignores offsets beyond it. After any accepted route, the Reader
   builds a fresh `BraillePresentation` (new `PresentId`, same regions where unchanged) so the
   helper moves the cursor/selection without retranslation.

B2 includes the app IPC term: the Reader's optimistic re-braille reaches BrlAPI in the gorca-side
budget; `TextOp::SetCaret` completion is measured separately (report p50/p99 of the app round
trip) and is not allowed to block the re-braille.

### 6.5 Backpressure and cancellation

- Reader -> service: `BrailleOut::show` uses a bounded mailbox (capacity 64 updates); on
  overflow the oldest queued `Show` is dropped (`braille_show_dropped`), Never the newest; pan and
  configure updates are coalesced (latest config wins; pan is idempotent state, refresh can be
  dropped if the mailbox is full).
- Service -> helper: one outstanding `Show`; a newer presentation during translation/write
  replaces the pending one (latest wins). The client still counts every dropped intermediate
  (`frames_coalesced`).
- Helper -> daemon keys: bounded channel capacity 64; if the daemon is wedged, newest keys are
  dropped with `key_dropped` (never unbounded memory).
- Epoch: presentations carry the Reader's epoch. A translated/written result is applied only if
  it belongs to the newest requested `PresentId`; an older epoch or older `PresentId` never
  overwrites a newer presentation. A route or state message carrying an older epoch is ignored
  by the Reader (`route_stale`). Pan/refresh do not change the epoch.
- Deadlines: translation + layout + write for a Ready display must ack (`Shown`) within 100 ms
  (target p99 <= 5 ms; measured ~0.1-0.5 ms expected); a missed deadline makes the client kill
  the helper (counted) and restart it. The speech lane is untouched by any of this.

### 6.6 Speech holds vs braille visual latency (amended 2026-12-21)

B1 measured p99 6.49 ms focus / 7.28 ms caret; 92–93% was the intentional Reader coalescing
hold plus timer wake (`STORM_HOLD` 4 ms for rapid cached focus, caret `HOLD` 5 ms for an
unexplained caret), while all other gorca stages p99 were <= 1.3 ms and helper+brltty
<= 0.8 ms. Those holds are speech/key-correlation policy, not display policy. Braille is
amended to be a latest-wins visual observer decoupled from them.

- **Speech unchanged.** `STORM_HOLD`, caret `HOLD`, role `settle_delay`, the duplicate-focus
  drop, speech key correlation, epoch advance and E-2 stale-speech cancellation are not
  changed. Braille rendering never mutates speech caret/held/expectation state and never emits
  speech.
- **Immediate visual state.** On an accepted focus or caret state change where the data the
  normal presentation needs is already available, the Reader builds and commits braille from
  the newest accepted state without waiting for the speech hold:
  - **Focus:** for a rapid cached focus hit held by `STORM_HOLD` in `Mode::Focus` with
    `braille.focus` enabled, render the same cached focus presentation immediately (same IR
    fields, gates, secret/withheld rules, status cells and cursor layout as the settled
    path). Do not bypass role `settle_delay`, duplicate-focus handling, the cache/fetch rule
    or a non-Focus mode. If the settled path later fetches/refines, braille emits the refined
    presentation when it arrives (latest wins).
  - **Caret:** on an accepted caret event held by `HOLD`, render the tracked line with the
    incoming offset as the visual cursor immediately, clamped/validated against the current
    tracked line and using the same secret/withheld gate; keep the incoming offset in
    speech's `held` state for key correlation. Do not render the old caret first, do not
    fetch, and ignore an invalid/out-of-range offset or missing tracked line (the speech hold
    proceeds normally).
- **Braille coalescing (bounded storms).** Braille has one pending-latest visual slot shared
  by focus/caret and a **2 ms trailing coalescing window**: if no braille build occurred in
  the last 2 ms the state change renders immediately (leading edge); further changes inside
  the window replace the pending slot, which renders once at window expiry. Thus at most one
  braille build/`Show` per 2 ms (<= 500/s under a 10k+ events/s storm), the latest state
  wins, and the coalescing timer uses an absolute deadline (`sleep_until`). The existing
  `BrailleOut` mailbox capacity 64 and helper one-slot latest-wins remain the downstream
  bound. No build occurs while disabled, not Ready or gated off; B-10 zero-display neutrality
  is unchanged.
- **No duplicate work / ordering.** When the speech hold later settles to the same visual
  state, suppress the duplicate `Show` (count it); emit only when the visual state changed
  (refinement, fetch, text/selection/status or epoch). Every `Show` carries the current
  `PresentId`/Epoch; a timer or reply for a superseded focus or caret must not emit braille;
  an older `PresentId`/Epoch never overwrites a newer one. Only the newest committed `Show`
  is routable; withheld presentations keep no routes.
- **Required tests.** (i) Focus: rapid cached focus renders immediately with the new epoch
  while speech remains held and later speaks unchanged; role settle, duplicate-focus, secret,
  gate and non-Focus negative cases do not render early; 10k focus events/s renders <= 500/s,
  last focus wins and Reader lag is unchanged. (ii) Caret: a held incoming offset renders
  immediately without changing speech `held`/`t.caret` or key correlation; a key claim and
  timed speech are unchanged; out-of-range, secret and withheld cases fail closed; no
  duplicate `Show` at hold expiry; an old timer/reply cannot emit. (iii) Ordering: slow-helper
  latest-wins and stale-epoch route tests. (iv) Rerun B1 (focus/caret p99 <= 5 ms target on a
  quiet host; rapid and isolated loops) and B3 L1 Δp99 <= 0.5 ms; existing focus-storm and
  EV-4 caret tests pass unchanged. This amendment changes no speech state machine
  (ADR-0001 §7.1 and E-2 remain as accepted).

## 7. Secret handling (fail-closed)

### 7.1 Relationship to ADR-0002 PR-0

PR-0 states that the perception layer's `PrivacyPolicy` and `Exclusion` rules never filter
speech, braille or navigation output (`docs/adr/0002-multimodal-perception-layer.md:355`). This
ADR does not amend PR-0 and adds no perception-policy check to braille. The withholding below is
the core's existing **secret mark** model (ADR-0002 X-1/X-5/X-6/X-10/X-11 and ADR-0022's secret
mark), already applied before presentation: password values are never spoken, sensitive app /
modal prompt / private-window snapshots carry secret marks, terminal/review secret lines are
masked, browse text is masked, and `PresIr::redacted()` is the existing type-level contract for
sinks that must not see secrets (its own comment names a braille display). Braille simply honours
that same contract and fails closed on any doubt.

### 7.2 Rules

- **Type barrier:** every IR reaching `render_braille` is a `Redacted`; line-based sources pass
  only the same masked text speech uses (`speakable::text_in` for browse, masked line text for
  review, terminal secret lines replaced). No code path hands raw `PresIr`, raw `WebDoc` text or
  raw `LineModel` text to the braille renderer or helper.
- **Secret field inside a normal presentation:** `FieldFlags::SECRET` renders the catalog marker
  `braille-hidden` with no span, no route, no cursor mapping; the marker length does not depend
  on the secret length. The field name ("Password") and role stay if the surrounding entry is not
  itself whole-secret.
- **Whole-secret presentation** (`IrFlags::SECRET`, `NodeSnapshot::is_sensitive`, X-5 sensitive
  app, X-6 prompt subtree, X-10 private window, secret document, sensitive review/browse surface,
  secret notification): the Reader emits `BraillePresentation::withheld(ui_lang)`: one region
  containing only `braille-hidden`, `route` empty, `cursor`/`selection` none, `withheld = true`.
  No node key, window title, app name, role, value, span or length reaches the backend.
- **Terminal and review secret lines** (X-11, `LineModel.secret_lines`): a line marked secret is
  replaced by the withheld marker for that line; surrounding lines are normal. A terminal screen
  marked secret as a whole is withheld as a whole.
- **Browse private/sensitive documents:** before building a browse line, the Reader checks the
  document's secret/sensitive state (the same flag used by speech/fusion); if set, the whole
  presentation is withheld, even if the line's own range is not a secret node.
- **No secrets in side channels:** the helper, translation cache, protocol logs and metrics see
  only redacted region text (or the literal marker). Diagnostics/explain already use
  `last_ir.redacted()`; braille counters contain only counts/enums/table names. Routing on a
  withheld presentation has no routes; a routing key produces `CellRoute::None` and is ignored.
  Withheld presentations are never restored from a flash and never mixed with previous content.
- **Toggle:** there is no setting to reveal secret content on braille; `[braille]` has no privacy
  key that weakens this. The existing speech rules are unchanged.

## 8. BrlAPI backend, helper process and reconnect

### 8.1 Why a helper process

- The portable release daemon is static musl and cannot dlopen glibc `libbrlapi`/`liblouis`
  (P-11); statically linking libbrlapi (polkit/auth, D-Bus/system dependencies) and liblouis into
  the portable binary is not a small or robust change.
- libbrlapi's blocking calls (`openConnection` auth handshake, writes to a stalled server, a
  pathological liblouis table) cannot be safely cancelled in-process; killing a disposable child
  enforces hard deadlines without abandoning unsafe threads or corrupting library state.
- A segfault/bug in a C library must not take down the reader (CLAUDE.md crash isolation spirit;
  systemd restarts the daemon only as a last resort). A helper crash is a link loss and reconnect.
- The client/helper boundary also lets core tests use a protocol test double without liblouis or
  brltty, and lets the helper be built for the host glibc while the daemon stays portable.

### 8.2 Process lifecycle and deadlines

- Spawn: the service spawns `gorca-braille-helper` when `braille.enabled = true` and stops it
  (stdin close, then SIGKILL after 200 ms if still alive) when disabled, when the daemon shuts
  down, or before a restart. Path resolution: `GORCA_BRAILLE_HELPER` env, then sibling of
  `current_exe()`, then `<prefix>/libexec/gorca/gorca-braille-helper`. Only the recorded child
  PID is ever signalled; nothing is killed by name or pattern (live-session safety).
- Protocol over the child's stdin/stdout (length-prefixed binary frames, §8.7), version
  handshake (`Hello` both ways, protocol 1; mismatch -> Unavailable + log, no respawn loop).
- Deadlines enforced by the client: `Hello` within 300 ms of spawn; `Shown` within 100 ms of a
  `Show` while Ready (target p99 <= 5 ms); `Pong` within 1 s of a `Ping` every 500 ms. On a missed
  deadline the client kills the helper, records `helper_stall`, and restarts with backoff
  100 ms -> 200 ms -> 400 ms -> 1 s (cap). It restarts indefinitely while enabled (no attempt
  cap); the backoff resets after 5 s of healthy operation. The helper itself catches normal
  BrlAPI errors and reconnects without a restart.
- Helper internal threads (std threads, in `src/helper/`):
  1. **IPC thread**: reads frames, decodes with `gorca-braille::proto` bounds, dispatches to the
     translation worker and BrlAPI thread, writes outgoing frames (single writer via mutex-free
     channel to one writer thread or the IPC thread itself; no locks around FFI).
  2. **Translation worker**: owns liblouis (all `lou_*` calls on this one thread, avoiding
     liblouis global-state concerns), validates tables (`lou_checkTable`), translates jobs with a
     one-slot latest-wins queue, returns `TranslatedPresentation` + validity counters. Table
     checks run off the presentation path; a slow/table error never blocks the BrlAPI thread or
     IPC. Because the whole process is disposable, a stuck `lou_translate` is bounded by the
     client's 100 ms deadline (kill) - no unsafe cancellation.
  3. **BrlAPI thread**: owns the handle; connects, re-enters TTY, reads keys and parameters,
     writes frames. It is the only thread calling `brlapi__*` (single-threaded handle use). A
     `poll()` loop over `[brlapi fd, wake pipe]` handles keys and writes without blocking the
     other; a stuck call is bounded by client kill.
  4. **Helper watchdog** (amendment 2026-12-21): a watchdog thread (20 ms tick) guards the
     blocking BrlAPI calls. If one call exceeds 200 ms and the BrlAPI socket fd is known, it
     calls `shutdown(fd)` to interrupt the call so the helper can reconnect in-process. If the
     call is still blocked at 1500 ms (including `openConnection`, which starts before a
     BrlAPI fd is known, and `enterTtyMode`), it writes one diagnostic line to stderr and calls
     `_exit(75)` (exit code 75). The helper is disposable, so this is safe; the client observes
     EOF/exit, records the link loss and restarts with backoff, and the client kill deadlines
     above remain the hard backstop for a wedged IPC thread. The same watchdog also drives the
     reconnect-backoff and flash-restore timers. Verified by protocol test
     `stalled_brlapi_connect_does_not_mask_pings_and_watchdog_exits` (exit status 75).
- On `Configure`: helper updates config, validates a new table override via liblouis, clears the
  translation cache when table/computer/dots changes, emits `Notice::TableFallback` once per bad
  value; on table failure it keeps the previous working table. Immediate layout changes
  (cursor/status/display_size/dots) re-layout the cached presentation; a `Show` is not needed
  for a pure layout change if the translated presentation is cached; if not, wait for the next
  `Show` (client re-sends its last presentation on Ready; the Reader re-presents on settings
  changes that affect text).
- On helper start/restart the client sends `Configure`, then the last `Show` (if any) once the
  helper reports Ready; the helper redraws it.

### 8.3 BrlAPI connection, discovery, keys and parameters

- Connection settings: pass `brlapi_connectionSettings_t { auth: NULL, host: NULL }` to
  `brlapi__openConnection` so libbrlapi uses its defaults: `/etc/brlapi.key` + polkit (P-1), or
  the `BRLAPI_AUTH`/`BRLAPI_HOST` environment overrides. No `[braille]` host/auth config keys are
  added in M10; the test harness sets `BRLAPI_HOST`/uses `-A auth=none`.
- Handle: allocate a buffer of `brlapi_getHandleSize()` bytes (aligned, zeroed) and pass it to
  every `brlapi__*` call; never use the global single-session functions (except
  `brlapi_getLibraryVersion`). Query `brlapi__getFileDescriptor(handle)` for the poll loop.
- After connect: `brlapi__enterTtyMode(handle, BRLAPI_TTY_DEFAULT, NULL)` (driver-independent
  `BRL_CMD_*` codes; P-4); re-apply key acceptance/ignore (reset on every enterTtyMode); read
  `DRIVER_CODE`, `DEVICE_MODEL`, `DISPLAY_SIZE`, `DEVICE_CELL_SIZE`, `DEVICE_IDENTIFIER`; watch
  `DEVICE_ONLINE`, `DISPLAY_SIZE`, `DEVICE_CELL_SIZE` with `brlapi__watchParameter` (callbacks
  only set atomics and wake the IO thread; the actual re-query happens on the IO thread after
  `readKey` returns `EINTR` or on the wake path). Fall back to re-querying on any `EINTR`/error
  path rather than assuming callbacks ran.
- Ready info: `cols`/`rows` from DISPLAY_SIZE (validated 1..=1024 cols, 1..=256 rows; invalid ->
  `Unavailable`/reconnect with counter), `cell_dots` 6 or 8 from DEVICE_CELL_SIZE (default 8),
  `driver` (short code, e.g. `vr`, `bm`, `fs`), `model`. `display_size` config clamps logical
  cols to hardware cols (`0` = use all).
- Keys: `brlapi__readKey(handle, 0, &code)` in a drain loop while poll reports readable; on each
  key decode with `brlapi__expandKeyCode` or bit masks (P-5), normalize to canonical key names
  (§8.6), send `HelperMsg::Key`. `EINTR` is retried, not a loss. Key flags: basic commands accept
  and ignore modifier flags; `ROUTE` accepts flags 0 or `BRLAPI_KEY_FLG_MOTION_ROUTE`, other
  flags are rejected (`key_flags_ignored`).
- Key acceptance (amended 2026-12-21): after every `enterTtyMode`, call
  `brlapi__ignoreKeys(handle, RANGE_ALL, NULL, 0)` first, then accept only exact codes with
  `brlapi__acceptKeys` (explicit accept overrides the ignore-all; verified against the brltty
  6.7 virtual driver). Never use `brlapi__acceptAllKeys` or `RANGE_ALL`: that also accepts
  `RESTARTBRL` (0x2000004a), and brltty 6.7 then defers restarting its braille driver on
  display unplug until the client disconnects, stretching unplug/replug to 2.5–2.8 s (past the
  B3 2 s budget). With explicit acceptance the harness unplug/replug reconnect is 0.033 s.
  - Always accepted (`RANGE_KEY`): the 17 basic command codes `FWINLT/FWINRT`, `HWINLT/HWINRT`,
    `CHRLT/CHRRT`, `LNUP/LNDN`, `TOP/BOT`, `LNBEG/LNEND`, `WINUP/WINDN`, `HOME/BACK`, `REFRESH`.
  - `routing_keys = false`: `ROUTE`/`ROUTE_LINE` are not accepted and stay with brltty;
    `routing_keys = true`: accept the two routing blocks `ROUTE` and `ROUTE_LINE` with
    `brlapi__acceptKeys(handle, RANGE_COMMAND, blocks, 2)` (block codes
    `BRLAPI_KEY_TYPE_CMD | (block << 16)`). `ROUTE` is mapped; `ROUTE_LINE` is accepted but not
    mapped to a route event in M10 (counted; Q-B10).
  - `extended_keys = true`: additionally accept via `RANGE_KEY` the exact extended command
    codes `HELP`, `INFO`, `PREFMENU` and function keys `SYM_FUNCTION..=SYM_FUNCTION+11`
    (X11 keysyms F1..F12; canonical `fn1..fn12`). `extended_keys = false`: only the basic set
    and routing blocks are accepted; all other commands/functions stay with brltty.
  - A key delivered to the helper that is not mapped (including a known key when its config
    disabled it) decodes as `Unknown`, counted and dropped. Unaccepted extended commands and
    functions are never accepted, so they stay with brltty and are not counted by gorca.

### 8.4 Writing frames

- Frame cells are the final ISO byte array (`cols * rows`, row-major, status cells included).
- Default path: `brlapi__writeDots(handle, cells.as_ptr())` - no charset/locale involvement,
  deterministic Unix socket write; cursor overlay dots 7/8 are already in `cells`. This is the
  only write call on the B1/B2 hot path.
- Server cursor path (`cursor = "blink"` or 6-dot fallback): call `brlapi__writeWText(handle,
  cursor, wide_ptr)` with a NUL-terminated `wchar_t` buffer (UTF-32 on Linux) of `cols * rows`
  cells encoded as `0x2800 | cell_mask`; `cursor` is `cell + 1` (full-display 0-based cell + 1)
  when a cursor exists and `0` (`BRLAPI_CURSOR_OFF`) when not. Exact cursor semantics and
  multi-row wrapping are verified in 0.4b against the virtual driver (P-6). If `writeWText` fails
  with a charset/ABI error, fall back to `writeDots` with the cursor mask (if 8-dot) or no
  cursor and log once.
- Always write the full display (no partial region updates in M10): frames are small (<= a few
  hundred cells), partial masks add error surface. Latest frame wins; a newer frame replaces a
  pending one on the BrlAPI thread before the write happens.
- Display resize (DISPLAY_SIZE change) triggers a Ready update with the new dims; the cached
  presentation is re-laid out and the full frame written; out-of-range routing cells are None.
- A successful write produces `HelperMsg::Shown { id, epoch, cells: cols * rows }`; failures are
  handled as IO loss.

### 8.5 Reconnect state machine

Pure transition table in `gorca-braille::state`; helper drives it, client extracts Ready/Lost for
keymap/notices.

| State | Event | Next | Actions |
|---|---|---|---|
| Disabled | `Enable(true)` + libs ok | Connecting{deadline: now+250 ms} | open handle/connect; emit Waiting |
| Disabled | `Enable(true)` + libs missing | Unavailable{MissingLib} | emit Unavailable; wait for Refresh/Configure |
| Unavailable | `Enable(false)` | Disabled | emit Disabled |
| Unavailable | `Refresh`/`Configure` while enabled | Connecting | retry dlopen/open |
| Disconnected{next} | `Timer(now)` with now>=next | Connecting{now+250 ms} | open/connect |
| Disconnected | `Enable(false)` | Disabled | close if any |
| Connecting | `Connected(info)` | Ready(info) | enterTtyMode, apply keys, read params, clear cache-free state, emit Ready, redraw last presentation; backoff reset |
| Connecting | `Failed(err)` | Disconnected{next: now+backoff} | close handle; schedule; count; emit Waiting (note Lost grace if was Ready) |
| Ready | `IoError` / `Eof` / `DeviceOnline(false)` | Lost{since: now} | close handle, emit Lost, schedule Disconnected{now+50 ms} |
| Ready | `Resized(info)` | Ready(info) | update info, re-layout cached presentation, write, emit Ready |
| Ready | `Enable(false)` | Disabled | leave TTY, close, emit Disabled |
| Lost | (immediate) | Disconnected{now+backoff} | close already done; emit Waiting |
| any | `Shutdown` | Disabled | leave TTY, close, exit |

Backoff: attempt numbers 1..N map 50, 100, 200, 400, 500, 500... ms (reset on Ready). Reconnect
target: any normal restart of brltty/unplug-replug completes within ~0.6 s (well under B3 2 s),
provided the client does not have to kill a wedged helper (worst case: kill 100 ms + respawn 10 ms
+ connect 250 ms + backoff <= 1 s; still < 2 s). Loss announcements: client arms a 2 s timer on
Ready -> Lost; if still not Ready at expiry and `report.braille`, emits `BrailleMsg::Notice
(DisplayLost)`; on the next Ready after that notice emits `DisplayConnected`. Loss shorter than
2 s produces no speech. `Unavailable` after a previous Ready is announced as `Unavailable` once.

### 8.6 Canonical braille keys

`gorca-braille::keys::BrailleKey` (Copy, names in `[a-z0-9_]`; chord spelling `brl+<name>`):

| Canonical name | BrlAPI block/arg | Basic? | Notes |
|---|---|---|---|
| `pan_left`, `pan_right` | FWINLT 23, FWINRT 24 | yes | page pan |
| `pan_left_half`, `pan_right_half` | HWINLT 21, HWINRT 22 | yes | half-page pan |
| `cell_left`, `cell_right` | CHRLT 19, CHRRT 20 | yes | one-cell pan |
| `line_up`, `line_down` | LNUP 1, LNDN 2 | yes | context-bound review/browse/chooser moves |
| `top`, `bottom` | TOP 9, BOT 10 | yes | |
| `line_start`, `line_end` | LNBEG 27, LNEND 28 | yes | |
| `win_up`, `win_down` | WINUP 3, WINDN 4 | yes | page moves |
| `home`, `back` | HOME 29, BACK 30 | yes | |
| `refresh` | REFRESH 127 | yes | forces redraw/reconnect attempt |
| `fn1`..`fn12` | `BRLAPI_KEY_SYM_FUNCTION` + function argument | no | argument 1..=12; others counted/ignored; exact encoding verified in 0.4b |
| `pref_menu`, `info`, `help` | PREFMENU 52, INFO 50, HELP 49 | no | extended; boundable when `extended_keys=true` |
| (routing) | ROUTE block 1, arg cell 0-based | positional | never a chord; `CellRoute` event |

Unbound canonical keys are swallowed (counted `key_unbound`; learn mode describes the chord).
Unknown/unsupported BrlAPI commands are never accepted (they stay with brltty); a code the server
nevertheless delivers decodes as `Unknown`, counted and dropped (§8.3).

### 8.7 Helper protocol (bounded)

- Framing: little-endian `u32 length` (payload length, max 1 MiB) + `u8 tag` + payload; strings
  `u16 len` + UTF-8 (text fields capped by presentation limits); counts bounded by schema maxima
  (regions <= 8, cells <= 8192, route spans <= 64 per region). Decode rejects overlong/truncated
  frames with `Error`/connection close, never panics or allocates unbounded (fuzz/property tests
  in 0.4a).
- Messages (`gorca-braille::proto`):

```rust
pub const PROTO_VERSION: u16 = 1;

pub enum ClientMsg {
    Hello { version: u16 },
    Configure { config: BrailleConfig },
    Show { presentation: BraillePresentation },
    Control { cmd: BrailleControl },
    Ping,
}

pub enum HelperMsg {
    Hello { version: u16, brlapi: Option<LibVer>, louis: Option<LibVer> },
    State { link: LinkWire },            // Disabled/Unavailable/Disconnected/Connecting/Ready/Lost info
    Key { key: BrailleKey, driver: Option<Arc<str>>, at_ms: u64 },
    Route { present: PresentId, hit: CellRoute, at_ms: u64 },
    Shown { id: PresentId, epoch: Epoch, cells: u32 },
    Notice { notice: HelperNotice },     // TableFallback { requested, fallback }, Unavailable, ...
    Pong,
    Error { code: u16, message: String },
}
```

- `at_ms` is a monotonic milliseconds-since-helper-start stamp for measurement; the client maps
  it or measures in its own clock for B1/B2. Text in `Show` is redacted by construction. The
  protocol carries no `PresIr`, no node names beyond route `NodeKey`/`DocId`, no secret markers.

## 9. Configuration: `[braille]` and schema 8

### 9.1 Keys, defaults, scopes and apply

`gorca-config` bumps `SCHEMA` from 7 to 8; a single pure migration `migrate_7_to_8` stamps
`schema = 8` with no renames (new keys keep defaults; CF-8/PR-9; add fixture `v7`). All rows use
`row_since(..., 8)` and `Apply::Live` (no restart key); `classify()` gains an explicit
`"braille"` branch before the default deny:

| Key | Type / values | Default | Kind (scope, vendor, privacy) | Apply | Meaning |
|---|---|---|---|---|---|
| `braille.enabled` | bool | `true` | Base, no vendor | Live | Master switch; false stops the helper and clears the display; true starts/reconnects. |
| `braille.display_size` | int 0..=120 | `0` | Base | Live | Logical columns; 0 = hardware columns; clamped to hardware cols, remaining hardware cells blank. |
| `braille.table` | string | `"auto"` | Focus, vendor | Live | `"auto"` or `lang=table` list; bare table applies to the UI language; literary tables only; `lou_checkTable` validated at runtime. |
| `braille.computer_braille` | enum `"auto" \| "always" \| "never"` | `"auto"` | Focus, vendor | Live | Auto: computer table in terminals, editable text/caret fields and code-like fields; literary elsewhere. |
| `braille.dots` | enum `"auto" \| "6" \| "8"` | `"auto"` | Base | Live | Effective cell dots; auto from DEVICE_CELL_SIZE. |
| `braille.cursor` | enum `"dots78" \| "dot7" \| "dot8" \| "blink" \| "off"` | `"dots78"` | Focus, vendor | Live | Cursor indicator style; dot styles fall back to blink on 6-dot. |
| `braille.status_cells` | enum `"off" \| "left" \| "right" \| "both"` | `"off"` | Base | Live | Gorca-rendered status cells reserved from content width. |
| `braille.routing_keys` | bool | `true` | Base | Live | Accept routing keys; false ignores ROUTE/ROUTE_LINE at BrlAPI. |
| `braille.focus` | bool | `true` | Focus, vendor | Live | Show focus/focus-ancestor/window and caret-line presentations. |
| `braille.change` | bool | `true` | Focus, vendor | Live | Show change presentations of the focused node. |
| `braille.extended_keys` | bool | `false` | Base | Live | Accept function/extended BrlAPI keys; false leaves them to brltty. |
| `braille.verbosity` | enum `"brief" \| "full"` | `"brief"` | Focus, vendor | Live | Brief uses catalog abbreviations for role/state words; full equals speech words. |
| `braille.flash` | bool | `true` | Focus, vendor | Live | Show notices/confirmations as 2 s flash messages. |
| `report.braille` | bool | `true` | Focus, vendor, privacy false (report default branch) | Live | Speak braille notices once: display lost/restored (after 2 s grace), unavailable, table fallback. |

- `classify("braille", key)`: `enabled`, `display_size`, `dots`, `status_cells`, `routing_keys`,
  `extended_keys` -> `(Base, false, false)`; `table`, `computer_braille`, `cursor`, `focus`,
  `change`, `verbosity`, `flash` -> `(Focus, true, false)`. `report.braille` falls through the
  existing report rule `(Focus, true, false)` (the table code adds it alongside the other report
  rows). No braille key is privacy-scoped; nothing lets a profile or extension reveal secrets.
- `Settings` gains `pub braille: BrailleSettings` and `pub report.braille: bool`; enums parse from
  the strings above with defaults on invalid values + diagnostics (never fails startup, ADR-0005
  7.4). `BrailleConfig` (sent to the service) is derived from these fields plus `ui_lang`; the
  Reader-only fields (`focus`, `change`, `verbosity`, `report.braille`) are consumed in core,
  helper ignores them.
- Docs/settings app: schema labels (`settings-section-braille`, `settings-key-braille-*-label/
  help`, `settings-key-report-braille-*`, `settings-opt-braille-*`) in `settings.msg` en+ru;
  `docs/config-reference.md` regenerated; Control1/Settings schema exposes the keys
  automatically (ADR-0011 A11Y-5). `gorca ctl set braille.cursor blink` works like any setting.

### 9.2 Hot reload and validation

- Every key is Live: the config task publishes the effective settings; the Reader rebuilds
  `BrailleConfig` and emits `Configure` (and re-presents if Ready); the service applies latest
  config; the helper validates tables and clears caches as needed. Changing `enabled` starts or
  stops the helper; changing `display_size`/`status_cells`/`cursor`/`dots` re-layouts; table,
  computer mode or language changes re-translate; verbosity changes re-render in the Reader.
- Validation: syntax/range errors in `gorca-config` are normal diagnostics with the default kept.
  Table existence/parse (`lou_checkTable`) is validated by the helper; a bad table keeps the last
  working table (or the registry default) and emits one `TableFallback { requested, fallback }`;
  the Reader speaks `notice-braille-table-fallback` once if `report.braille`. `gorca config
  check` stays pure and checks syntax only; runtime status/counters are logged.

## 10. Commands and keymap integration (amends ADR-0005)

### 10.1 New core commands

`CoreCmd` gains seven variants (names are stable config identifiers; help in `commands.msg`):

| Variant | Name | Contexts | Interrupts | Bypass | Help key |
|---|---|---|---|---|---|
| `BraillePanLeft` | `braille.pan_left` | ANY | false | CHOOSER, PROMPT | `cmd-braille-pan-left` |
| `BraillePanRight` | `braille.pan_right` | ANY | false | CHOOSER, PROMPT | `cmd-braille-pan-right` |
| `BraillePanLeftHalf` | `braille.pan_left_half` | ANY | false | CHOOSER, PROMPT | `cmd-braille-pan-left-half` |
| `BraillePanRightHalf` | `braille.pan_right_half` | ANY | false | CHOOSER, PROMPT | `cmd-braille-pan-right-half` |
| `BraillePanLeftCell` | `braille.pan_left_cell` | ANY | false | CHOOSER, PROMPT | `cmd-braille-pan-left-cell` |
| `BraillePanRightCell` | `braille.pan_right_cell` | ANY | false | CHOOSER, PROMPT | `cmd-braille-pan-right-cell` |
| `BrailleRefresh` | `braille.refresh` | ANY | false | CHOOSER, PROMPT | `cmd-braille-refresh` |

- All are `Availability::Implemented`, `max_press = 1`. Handlers emit
  `ReaderEffect::Braille(BrailleEffect::Ctl(...))`; they do not advance the epoch (`interrupts:
  false`), do not stop speech, and are no-ops (counted) when no display is Ready. Refresh asks
  the service to resend/retranslate the current presentation and to retry a lost connection
  immediately.
- Routing is not a command and has no chord; it is a positional `BrailleRouteEvent`
  (`KeyClass::BrailleRoute`) produced by the input lane from helper route events (§6.4).
- No `braille.toggle` command is added in M10; `enabled` is toggled via settings/Control1.

### 10.2 `brl+` chord syntax and keymap layers

- `ChordSpec` gains `braille: bool`; a chord starting with `brl+` is parsed as
  `brl+<canonical key name>` (no other modifiers, no `*N` press count; error otherwise). The key
  name is validated at compile time by `gorca-braille::keys::parse`, giving a `BadChord` diagnostic
  for unknown names. Display: `brl+pan_left`, etc.
- `gorca-input-api`: `Modifiers::BRAILLE` (virtual bit, like `GORCA`); `KeyRef::Brl(BrailleKey)`;
  `ChordKey { mods: BRAILLE, key: Brl(..) }` (lock bits never involved); `CompiledKeymap` lookup
  works unchanged. `active_chords`/grab compilation filter out any chord with `BRAILLE` (K-12:
  braille chords never produce Mutter keycode grabs or keysym matching).
- Input lane: receives `BrailleInput::{Key { key, driver, at }, Route(BrailleRouteEvent)}` on a
  bounded channel. `Key` looks up the `brl+` chord in the active compiled keymap (with `driver`
  selecting a driver layer, below); bound -> `KeyClass::Command(CmdId)` with normal epoch
  interrupt policy (`CmdSpec.interrupts`), unbound -> swallowed (learn mode -> described using
  the bound command's help or `braille-key-unbound`). `Route` in InputHelp is dropped (counter);
  otherwise the lane advances the epoch and emits `KeyIntent { class: BrailleRoute(..) }`.
  Synthetic `KeyEvent` fields for braille command intents are zero/`pressed`; nothing uses them
  for echo or injection.
- Layering and conflicts: braille chords follow ADR-0005 KC-1..KC-10 (user > shipped presets,
  tombstones `none`, same-context duplicate diagnostics, contexts chooser/prompt are modal and do
  not fall through unless bypass/context binding). Braille chords are exempt from KC-5's
  "plain chord" rule (they never reach the keyboard) and cannot be used in extension default
  bindings (core/user data only).
- Shipped defaults live in a new shared preset `crates/gorca-config/presets/braille.toml`
  embedded as `Presets::braille`, merged after the selected keyboard preset and before the user
  file. It binds in `global`, `browse`, `review` (global review bindings suffice), `chooser`,
  `prompt`:

```toml
[keymap.global]
"brl+pan_left" = "braille.pan_left"
"brl+pan_right" = "braille.pan_right"
"brl+pan_left_half" = "braille.pan_left_half"
"brl+pan_right_half" = "braille.pan_right_half"
"brl+cell_left" = "braille.pan_left_cell"
"brl+cell_right" = "braille.pan_right_cell"
"brl+refresh" = "braille.refresh"
"brl+line_up" = "review.above"
"brl+line_down" = "review.below"
"brl+win_up" = "review.prev_page"
"brl+win_down" = "review.next_page"
"brl+top" = "review.top"
"brl+bottom" = "review.bottom"
"brl+line_start" = "review.start_of_line"
"brl+line_end" = "review.end_of_line"

[keymap.browse]
"brl+line_up" = "browse.cursor_prev_line"
"brl+line_down" = "browse.cursor_next_line"
"brl+win_up" = "browse.cursor_page_up"
"brl+win_down" = "browse.cursor_page_down"
"brl+top" = "browse.cursor_top"
"brl+bottom" = "browse.cursor_bottom"
"brl+line_start" = "browse.cursor_line_start"
"brl+line_end" = "browse.cursor_line_end"

[keymap.chooser]
"brl+line_up" = "chooser.prev"
"brl+line_down" = "chooser.next"
"brl+win_up" = "chooser.page_up"
"brl+win_down" = "chooser.page_down"
"brl+top" = "chooser.first"
"brl+bottom" = "chooser.last"

[keymap.prompt]
"brl+cell_left" = "prompt.cursor_left"
"brl+cell_right" = "prompt.cursor_right"
"brl+line_start" = "prompt.cursor_home"
"brl+line_end" = "prompt.cursor_end"
"brl+line_up" = "prompt.history_prev"
"brl+line_down" = "prompt.history_next"
```

  (`review.prev_page`/`review.next_page` names follow the existing review page commands; the
  slice checks the exact `CoreCmd` names.) Display keys execute ordinary commands, so they carry
  their normal speech; a future "silent braille navigation" option is deferred (Q-B3). Default
  `fn1..fn12`, `pref_menu`, `info`, `help` are unbound (available when `extended_keys=true` for
  user bindings, e.g. `"brl+fn1" = "info.where_am_i"`).

### 10.3 Per-display-driver bindings as data

- Driver layers are config tables `[keymap."brl:<driver>".<context>]` (driver = BrlAPI
  `DRIVER_CODE`, e.g. `vr`, `bm`, `fs`, lower-case). They may contain only `brl+` chords (a
  non-braille chord in a driver table is a load diagnostic and ignored). Shipped driver rows can
  live in `presets/braille.toml` (or per-driver preset strings) and user rows in `gorca.toml`;
  the loader collects them into a driver-layer map keyed by driver code.
- Lookup precedence for a braille chord in mode context C with active driver D: (1) driver D's
  context C, (2) driver D's global, (3) user general context C, (4) user general global,
  (5) preset general context C, (6) preset general global. Within each group a tombstone blocks
  that group's lower context/global and stops fall-through to the next group (the user explicitly
  unbound the key for that driver); if driver D has no entry at all, lookup falls to general.
  Ties/duplicates produce the existing keymap diagnostics.
- `CompiledKeymap` gains `driver_tables: BTreeMap<Box<str>, [Table; 6]>` and
  `lookup_braille(mode, chord, presses, driver)`; hardware key lookup is unchanged. The input
  lane passes the driver string from the key event (helper Ready driver; key events carry it).
  No recompilation happens when a display connects.
- Initial shipped driver table has **no** per-driver rows: brltty already maps hardware keys to
  generic `BRL_CMD_*` commands (`enterTtyMode(..., NULL)`), so the generic preset covers every
  driver. The mechanism exists for quirks found on real displays (recorded in the checklist with
  driver code/model and added as data-only rows, no Rust branches). A test fixture with a fake
  driver proves the layering, tombstones and precedence.

### 10.4 Learn mode, chooser command list and Control1

- Learn mode (`InputHelp`) describes braille command chords like keyboard chords (swallow, speak
  the bound command's help; unbound -> `braille-key-unbound`); route keys are dropped silently in
  learn mode with a counter.
- The commands chooser (`chooser/sources/commands.rs`) shows braille bindings with `brl+` chord
  text; `gorca ctl commands list` prints them; `Commands.Bind` (Control1) accepts `brl+...`
  chords through the same config parser. `xtask deps`/strings/legacy run unchanged.

## 11. i18n, braille verbosity and new catalog keys

- New catalog file `catalog/{en,ru}/braille.msg` (PR-11 both languages):
  - Abbreviation entries are named `br-<base-key>` where `<base-key>` is an existing `MsgId` key
    (for example `br-role-button = btn`, `br-role-check-box = chk`, `br-state-checked = chk`,
    `br-state-expanded = exp`, `br-role-heading = h`; ru: `br-role-button = кнп`,
    `br-state-checked = отм`). `gorca-i18n/build.rs` emits `MsgId::braille_abbrev(self) ->
    Option<MsgId>` by matching keys that start with `br-` and stripping the prefix; a base word
    without a `br-` entry falls back to the full translation. Missing translations fail the
    existing catalog tests.
  - Marker: `braille-hidden = hidden` / `скрыто` (secret fields, whole-secret presentations,
    secret lines).
  - Learn mode: `braille-key-unbound = unbound braille key` (ru equivalent).
- `commands.msg`: `cmd-braille-pan-left`, `cmd-braille-pan-right`,
  `cmd-braille-pan-left-half`, `cmd-braille-pan-right-half`, `cmd-braille-pan-left-cell`,
  `cmd-braille-pan-right-cell`, `cmd-braille-refresh` (en+ru).
- `notices.msg`: `notice-braille-lost`, `notice-braille-connected`,
  `notice-braille-unavailable`, `notice-braille-table-fallback` with `{table}`/`{fallback}`
  placeholders (en+ru).
- `settings.msg`: section, key labels/helps, option labels for all `[braille]` enums and
  `report.braille` (en+ru).
- `gorca-present::render_braille` resolves catalog text through the existing `RenderOpts`
  language (`ui_lang`); region `lang` comes from `Field.lang` (BCP-47 interner) for translation.
  Braille abbreviation selection is a pure function of `(MsgId, BrailleVerbosity)`, tested
  against speech equivalence at `full`.
- PR-7: all new user-facing (spoken, brailled or displayed) strings go through the catalog;
  `xtask strings` covers new crates automatically and any allowed literal gets an entry in
  `xtask/strings.allow` only for non-user-facing data (table names, log fields).

## 12. Invariants

- **B-1 Never blocks.** The Reader never awaits braille; `BrailleOut::show/configure/control`
  never block; no lock is shared with the speech lane; speech latency and the Reader loop do not
  depend on the helper's health. Deadlines are enforced by the client killing/restarting its own
  helper, never by a synchronous FFI call in the daemon.
- **B-2 One source.** Every braille presentation comes from the same `PresIr`/line model as the
  corresponding speech output; `render_braille` is the only braille text path besides line
  builders; at `verbosity = full` its words equal speech; no braille-only composer exists.
- **B-3 Redacted by type.** Only `Redacted` or already-masked line text reaches `render_braille`,
  the protocol or the helper; a withheld presentation has no node/region content, span, title or
  route; secret text never enters translation, cache, logs, diagnostics or the helper.
- **B-4 Latest wins / epoch.** A translation/write applies only to the newest presentation; an
  older epoch or `PresentId` never overwrites a newer one; pan/refresh never change the epoch or
  speech; stale routes are ignored.
- **B-5 Routing accuracy.** Cell -> source offsets come from validated liblouis position arrays;
  invalid arrays disable routing for the region instead of guessing; routes never exist on
  status cells, withheld regions, stale presentations or beyond content; a route either moves a
  real cursor/caret or is counted as denied.
- **B-6 Bounded reconnect.** Normal reconnect backoff is capped at 500 ms and reconnect completes
  within 2 s (B3); BrlAPI key acceptance is explicit (`ignoreAllKeys` + `acceptKeys`, never
  `RESTARTBRL`; §8.3) so brltty restarts its braille driver on unplug without waiting for the
  client; every helper operation has a client deadline (Hello 300 ms, Shown 100 ms, Ping/Pong
  1 s) and the helper hard-exits (code 75) at 1500 ms after a 200 ms `shutdown(fd)` (§8.2); a
  stalled binary or C call is killed/restarted; reclaim never touches anything but the recorded
  child PID.
- **B-7 Dots and tables.** Dots 7/8 overlays only on effective 8-dot; effective 6-dot masks cells
  to 6 dots, disables selection masks, uses server blink for dot cursor styles, and resolves
  computer style to a 6-dot literary table; capitals come only from the table; unknown output
  bits are counted and truncated.
- **B-8 Keys are data.** Braille command keys use the ADR-0005 compiler via `brl+` chords; no
  Mutter grabs are derived; unbound chords are swallowed; routing is a positional event, not a
  chord; driver-specific bindings are data layers with the precedence of §10.3.
- **B-9 Exhaustive state machines.** Link, frame/flash, and key normalization are explicit enums
  with exhaustive matches (no wildcard arms in `gorca-braille` state code); every transition is
  covered by a pure test.
- **B-10 Zero-display neutrality.** With `braille.enabled = false`, missing libraries/helper or no
  display, the Reader pays at most one atomic state check per presentation point and allocates
  nothing for braille; no helper is spawned while disabled; existing L1/K2/I1/D1 gates are
  unchanged (Δp99 within the existing tolerance).
- **B-11 Bounded hostile input.** Protocol frames/strings/counts, presentation scalars, display
  dimensions, translation chunks and key queues are bounded; malformed frames/parameters produce
  an error/link loss and counters, never a panic, unbounded allocation or daemon stall.
- **B-12 PR-0 unchanged.** Braille adds no perception-policy filter; withholding is the existing
  core secret-mark/redaction contract already applied to speech and plugins.

## 13. Failure modes

| Failure | Detection | Behaviour | Speech/L1 impact |
|---|---|---|---|
| No `libbrlapi`/`liblouis` or unsupported ABI | helper dlopen/version check at start or after Restart | helper reports `Unavailable`; link `Unavailable`; no retry until Refresh/config change; notice once if `report.braille` | none; helper idle |
| Helper binary missing or dies immediately | spawn error / EOF; backoff cap 1 s | link `Lost`/`Waiting`; `Unavailable` if handshake never succeeds; counters; notice once after a previous Ready | none |
| No brltty / connection refused | `openConnection` error | `Disconnected`, retry 50..500 ms forever while enabled; silent until first Ready; display appears when brltty starts | none |
| brltty restart / display unplug while Ready | EOF/read-write error or `DEVICE_ONLINE=false`; brltty 6.7 restarts its driver without deferral because the helper never accepts `RESTARTBRL` (§8.3) | `Lost` -> backoff reconnect <= 2 s (harness unplug/replug reconnect 0.033 s); redraw last presentation on Ready; spoken loss/back only after 2 s grace | L1 Δp99 <= 0.5 ms (B3) |
| Display resize | `DISPLAY_SIZE`/`DEVICE_CELL_SIZE` watch or EINTR re-query | `Ready` updated; re-layout cached presentation; write full frame | none |
| Bad `braille.table` value | syntax check in config or `lou_checkTable` in helper | config diag (syntax) or keep previous/registry table, `TableFallback` notice once per value | none |
| Translation slow/stuck or liblouis crash | no `Shown` within 100 ms; EOF/exit | client kills helper, respawns, reconnects, re-sends last presentation; counters; previous dots stay on hardware | none; speech unaffected |
| BrlAPI write/connect stuck | helper watchdog after 200 ms (`shutdown(fd)`) or hard exit 75 at 1500 ms, covering pre-fd `openConnection` and `enterTtyMode` (§8.2); `Pong`/`Shown`/`Hello` deadline | helper exits/reconnects; client observes EOF/exit or kills the helper; restart + backoff; reconnect <= 2 s | none |
| Key/route flood | bounded channel full | newest keys dropped with counter; routes cheap; no unbounded memory | none |
| Routing on stale/secret/status cell | `PresentId` mismatch / `CellRoute::None` / withheld | ignored with counter, no cursor move, no speech | none |
| Huge text/display from app or server | scalar/region/dimension bounds | truncate with counters; invalid display dims -> reconnect/Unavailable | none |
| Secret canary in any input | tests + redaction by type | withheld marker only; no route; no translation/log/cache | none |
| Config change while disconnected | config task -> Reader -> service `Configure` | config applied; helper uses it on next Ready | none |
| Daemon exits/crashes | helper stdin EOF / systemd cgroup kill | helper exits; no orphan (also optional `PR_SET_PDEATHSIG` on spawn) | n/a |

## 14. Testing strategy without hardware

### 14.1 Pure tests (0.4a)

- Unit tests for cells/masks, table registry/policy matrix (language x style x dots x
  `computer_braille` x overrides), override grammar, layout (wrapping, joins, clamping, pan
  amounts, cursor-follow, selection/cursor masks, 6-dot degradation, status cells/widths,
  overflow glyphs), route map resolution (linear/browse/review/fixed, off-window, status cells,
  withheld) and flash transitions.
- Protocol codec round-trip and property tests: arbitrary frames never panic; length/count
  corruptions are rejected; limits enforced.
- State-machine table tests for `LinkState` and frame/flash scheduling (every event x state;
  no wildcard arms).
- Golden-layout tests with a fake `Translator` returning fixed cells/maps (e.g. contractions
  mapping several source scalars to one cell, cap sign cells mapping to input 0) to lock routing
  and cursor behavior before liblouis exists.

### 14.2 Golden liblouis corpus (0.4b)

- Fixture `crates/gorca-braille-brlapi/tests/golden/tables.tsv` (or JSON-lines) generated on
  Debian 13 / liblouis 3.33.0 with the system Python `louis` oracle; header pins liblouis and
  table versions. Columns: table, mode flags, input text (scalars), cursor, expected cells (hex),
  expected `inputPos`/`outputPos` (or expected cursor cell), expected fallback.
- Tables covered: `ru-litbrl.ctb`, `ru.ctb`, `ru-ru-g1.ctb`, `en-us-g1.ctb`, `en-us-g2.ctb`,
  `en-ueb-g1.ctb`, `en-ueb-g2.ctb`, `en-us-comp8.ctb`; cases: Cyrillic/Latin capitals (dots
  7/8), punctuation, digits, contractions with cursor in/out of contractions, mixed script words,
  empty/space-only text, long line (500 scalars), a bad table name, 6-dot fallback, unknown
  characters. Tests run the real helper's liblouis wrapper (dlopen) and compare exact cells/arrays;
  if liblouis is absent the test reports SKIP explicitly (never silent pass), and CI for 0.4
  requires liblouis-data 3.33.
- Fuzz/property tests for `lou_translate` result validation (out-of-range/backward positions ->
  mapping dropped, cells kept) using a fake translator.

### 14.3 Core/pipeline tests with a test double (0.4c)

- A recording `BrailleOut` mock verifies focus/change/review/browse/chooser/prompt/notice
  emission, gates, withheld presentations, PresentId/Epoch ordering, coalescing overflow, state
  Ready re-presentation and zero emission when not Ready.
- A scripted helper-protocol test double (`GORCA_BRAILLE_HELPER` executable in tests) lets
  daemon/core tests drive keys, routes, state changes, delays and stalls without brltty/liblouis;
  used for B2 gorca-side latency and helper-kill recovery unit/integration tests.
- Update `chooser/present.rs` tests: replace stub `VirtualBraille` with `render_braille` and
  assert full-verbosity equality and brief abbreviation mapping; add review/browse/focus tests
  asserting braille text equals speech-masked text and routes match spans.

### 14.4 Private-session integration with brltty's virtual display (0.4b/0.4d)

- Harness in `tests/harness/braille/` (test-engineer): starts a private `brltty` using the
  virtual Braille Display driver (`-b vr -d server:<private-socket> -x no -A auth=none -n -P
  <pidfile> -L <log>`) and a virtual display peer implementing the `vr` protocol (P-10): sends
  `cells <cols> [rows]`, records every dots line, injects `<CellCommand> Route <n>`,
  `LnDn`, `WinDn`, `Function <n>`, etc., can close/reopen the socket to simulate unplug/replug,
  and can resize via `cells`.
- Isolation: both the private brltty and the gorca/helper processes run in a private unprivileged
  user+network namespace (`unshare -Urn` or bubblewrap if available) with its own loopback, so
  the default `/var/lib/BrlAPI` and TCP port 4101 are private; `BRLAPI_HOST=127.0.0.1` forces the
  TCP path and `-A auth=none` disables auth on the private server only. Unique temp runtime dir,
  socket path, pidfile and log per run; only recorded PIDs are killed; system `brltty.service` is
  never started or touched; live `/var/lib/BrlAPI` is never used. (Exact `unshare` recipe and
  whether libbrlapi uses `BRLAPI_HOST` exclusively over the Unix socket are verified in 0.4b;
  fallback is a private mount namespace hiding `/var/lib`.)
- Scenarios: display connect -> focus/caret/change; pan page/half/cell; all cursor/dots/status
  settings; ru and en tables + computer braille in terminal/edit + contracted override; review
  line/zone routing and browse line routing; display keys (line/page/chooser/prompt); flash
  notice + restore; chooser/prompt rendering; unplug/replug and brltty restart during an L1 loop;
  resize; hot reload of each `[braille]` key; helper SIGSTOP/SIGKILL; secret canary sweep
  (password field, X-5 app, X-6 dialog, X-10 private window, terminal secret line) with zero
  canary bits/cells/strings on the virtual display, in helper inputs, cache, explain, logs and
  diag bundle.
- End-to-end browser/terminal review routing: private-session Firefox/Terminal/Text Editor runs
  reuse the existing parity harness worlds; M10 acceptance includes routing in Text Editor,
  Terminal and Firefox.
- Key acceptance check (amended 2026-12-21): the harness validates that the helper never
  accepts `RESTARTBRL` (§8.3), so brltty 6.7's `vr` driver restarts immediately on
  unplug/replug (measured reconnect 0.033 s; accepting `RESTARTBRL` stalls 2.5–2.8 s). The
  `unplug_replug` scenario currently runs with `extended_keys=false`; `extended_keys=true`
  explicit acceptance is covered by the `display_keys` scenario and unit tests asserting the
  accepted code set and that `RESTARTBRL` decodes as `Unknown`.

### 14.5 Gates B1–B3 (0.4d, perf-engineer; quiet-host procedure PR-10)

- **B1:** scripted focus changes and caret moves; measure stimulus -> virtual display peer
  receiving matching dots end-to-end and helper `Show` -> `Shown`/write ack; report p50/p95/p99
  for focus (target <= 5 ms, ceiling 15 ms) and caret (target <= 5 ms, ceiling 15 ms). Run
  both isolated and rapid/storm loops (the rapid loop is the speech `STORM_HOLD`/`HOLD` path
  decoupled by §6.6); confirm the braille coalescing window keeps p99 <= 5 ms and that
  speech holds/tests are unchanged.
- **B2:** virtual display injects `Route <n>` at a known cell; measure route injection -> Reader
  gorca-side re-braille write observed (target <= 5 ms, ceiling 15 ms) and separately the app
  `SetCaret` IPC round trip (reported, excluded from the gorca-side number); matrices in Text
  Editor, Terminal and Firefox browse.
- **B3:** run the L1 (or equivalent keypress-to-speech) loop; during it restart the private
  brltty, unplug/replug the virtual display (close/open the peer socket), and kill the helper;
  assert baseline L1 p99 vs event L1 Δp99 <= 0.5 ms, reconnect (dots restored) <= 2 s, zero
  lost/stale speech, zero daemon restarts. Reconnect relies on the explicit key acceptance
  excluding `RESTARTBRL` (§8.3); harness unplug/replug reconnect is 0.033 s. Record
  governor/load; keep failing results.
- **Additional measurements:** translation/cache costs (expected p99 < 1 ms per frame),
  zero-display Reader overhead (L1 Δp99 with braille enabled but no display, and disabled, within
  noise; no helper process while disabled), golden corpus pass count, secret canary zero hits,
  hot-reload latency (each key applied live <= 100 ms, no speech interruption).

### 14.6 Real-display checklist (M20 tester or owner; Q4)

`docs/plan/checklists/braille.md` (new, en; items checked by the tester):

1. Detection: driver code/model, columns/rows, cell dots (6/8); 6-dot degradation behavior.
2. Focus, caret, change, window/ancestor presentations; editing line with cursor; 8-dot
   cursor/selection styles (`dots78`, `dot7`, `dot8`, `blink`, `off`).
3. Panning: page/half/cell; cursor follow at line ends; multi-row wrap if hardware has rows.
4. Display keys: line up/down, top/bottom, line start/end, page moves in focus/review/browse,
   chooser/prompt items; function/extended keys with `extended_keys=false` (brltty behavior) and
   `true` (bound `fn`/`pref_menu` etc.).
5. Routing in GNOME Text Editor (edit and review), GNOME Terminal (terminal view/review line),
   Firefox browse (link, text, form field, heading) and review; status cell routing is a no-op.
6. Tables: Russian UI + Russian literary, Russian computer braille in terminal/fields, English
   literary, contracted English override, mixed Russian/English; caps (dots 7/8, Cyrillic/Latin),
   digits, punctuation; table fallback notice on a bad name.
7. Status cells off/left/right/both; mode letters, flags, overflow indicators; narrow display
   suppression.
8. Notices/confirmations/notifications flash and restore; display unplug/replug/reconnect;
   brltty restart; daemon restart.
9. Secret checklist: password field, sensitive app (KeePassXC or `pinentry`), modal polkit
   prompt, private browser window, terminal password prompt — only the withheld marker, no
   content, routing does nothing.
10. Hot reload of every `[braille]` key from `gorca ctl`/settings; `report.braille` notices;
    learn mode describes braille keys; `gorca ctl commands list` shows `brl+` bindings.
11. Record driver code/model and any key that needs a per-driver data row (add to
    `presets/braille.toml` as data; no code change).

## 15. Slices for 0.4.0

Disjoint paths per slice; implementing slices run `/gate`; D-Bus/private tests use `/live-test`
rules and private sessions only. CF-8 (one schema bump) and CF-9 (append-mostly catalogs) apply.

### 0.4a — Pure crate `gorca-braille` + golden layout tests (rust-engineer)

- **Owns:** new `crates/gorca-braille/**` (cell, present, config, tables, keys, translate,
  layout, state, proto + tests, SPDX GPL-3.0-or-later), root `Cargo.toml` (workspace member/dep),
  `xtask/src/deps.rs` (`NEUTRAL`, `TOKIO_FREE`), `xtask/src/legacyrule.rs` (`CONSUMERS`).
- **Content:** all types and pure algorithms in §3–§5; fake-translator golden layout/route tests;
  protocol codec limits/property tests; state-machine exhaustive tests; no FFI/no I/O.
- **Exit:** `cargo xtask deps`, `legacy`, `fmt`, `clippy`, tests green; 0 deps on tokio/FFI;
  ADR §3/§4/§5 shapes compile as unit-tested Rust.

### 0.4b — Helper binary, FFI, liblouis and virtual-display harness (c-cpp-engineer + test-engineer)

- **Owns:** `crates/gorca-braille-brlapi/Cargo.toml` (deps `libc`, `gorca-braille`,
  `gorca-model`; the bin target), `crates/gorca-braille-brlapi/src/bin/gorca-braille-helper.rs`,
  `crates/gorca-braille-brlapi/src/helper/{ffi,brlapi,louis,translate,server}.rs`,
  `crates/gorca-braille-brlapi/tests/{golden,protocol}/**`, new `tests/harness/braille/**`
  (virtual `vr` peer, private brltty launcher, namespace wrapper), test helper scripts.
  `src/lib.rs` stays the stub in 0.4b; the daemon-side service (`src/service.rs`,
  `src/client.rs`, `src/watchdog.rs`, `src/lib.rs`) is owned by 0.4c after this slice, so the
  package is edited sequentially (0.4b helper files, then 0.4c service files); `C-1` of 0.4c
  touches disjoint crates and can run in parallel with 0.4b.
- **Content:** dlopen/ABI checks, canonical key normalization and extended-key ranges, parameter
  watch/query, writeDots/writeWText, reconnect SM, translator worker with `lou_translate` position
  validation, cache, internal watchdog, protocol server, flash timer; golden corpus (real
  liblouis, pinned 3.33.0, explicit SKIP if absent); virtual brltty `vr` harness and
  private-session tests (connect, write, routing injection, display keys, resize, unplug/replug,
  brltty restart, helper kill); B3 reconnect behavior (helper side) and helper protocol tests.
  The helper is tested by spawning `CARGO_BIN_EXE_gorca-braille-helper` and driving the protocol
  directly plus the virtual display; it does not need `BrailleOut` yet.
- **Exit:** golden corpus 100% on liblouis 3.33; harness scenarios pass in the private namespace;
  reconnect <= 2 s; protocol malformed-input tests; `/gate`; no live-session access.
- **Prerequisite flagged to orchestrator:** `brltty` executable must be available to the test
  environment (not started via systemd; see Q-B5); without it tests report SKIP and 0.4b is not
  accepted.

### 0.4c — Pipeline, configuration, keymap, i18n and docs (rust-engineer + tech-writer)

Internal sub-slices with disjoint files, sequential where they share a crate; all after 0.4a,
C-1 can run beside 0.4b, C-2 after 0.4b; all before 0.4d:

- **C-1 config/keymap/input (rust-engineer):**
  - `crates/gorca-config/src/{settings.rs,load.rs,keymap.rs,lib.rs}`,
    `crates/gorca-config/presets/braille.toml` (new), `presets.rs` (shared preset),
    `crates/gorca-config/tests/fixtures/v7*` (migration fixture); schema 8, rows, `classify`,
    `BrailleSettings`, migration `7 -> 8`, keymap `brl+` parsing, driver tables loader,
    `[keymap."brl:<driver>".*]`.
  - `crates/gorca-input-api/src/{keymap.rs,event.rs,lane.rs,braille.rs,lib.rs}` (new braille
    module): `Modifiers::BRAILLE`, `KeyRef::Brl`, `KeyClass::BrailleRoute`, `BrailleInput`,
    `CompiledKeymap` driver tables/lookup_braille, input lane braille channel/epoch/learn
    handling, grab filtering K-12.
  - `crates/gorca-core/Cargo.toml` (add `gorca-braille`) and
    `crates/gorca-core/src/commands/{table.rs,spec.rs,handlers.rs,compile.rs,keys.rs,control.rs}`:
    7 `CoreCmd`s, handler effects, chord compile of `brl+`, grab filters, learn describe, command
    list display, Control1 bind parsing.
  - `crates/gorca-i18n/catalog/{en,ru}/braille.msg` (new), `commands.msg`, `notices.msg`,
    `settings.msg`; `gorca-i18n/build.rs` abbreviation lookup; catalog tests.
- **C-2 presentation/reader/daemon (rust-engineer):**
  - `crates/gorca-present/src/{braille.rs (new),lib.rs}`, `crates/gorca-present/Cargo.toml`;
    `render_braille`, brief abbreviations, marker, routing spans, tests.
  - `crates/gorca-output-api/src/braille.rs`: `BrailleOut`, `BrailleLink`, `BrailleControl`,
    re-exports from `gorca-braille`; delete stub types; update `chooser/present.rs` tests.
  - `crates/gorca-braille-brlapi/src/{service.rs,client.rs,watchdog.rs,lib.rs}` (+ Cargo.toml
    tokio/gorca-rt/output-api deps): daemon-side `BrailleService` (latest-wins mailbox, process
    supervision, deadlines, protocol client, state/notice grace timers, key/route forwarding),
    replacing the stub `BrlapiBackend`.
  - `crates/gorca-core/src/{reader.rs,present/**,review/**,browse/**,chooser/**,text/**,runtime.rs,lib.rs}`:
    `ReaderMsg::Braille`, `ReaderEffect::Braille`, `ReaderSenders.braille`, presentation builders
    for focus/change/text/review/browse/chooser/prompt/info/notices (with withheld/secret rules),
    routing handlers (focus/review/browse), gates, state re-presentation, backpressure/coalescing,
    tests.
  - `crates/gorca-daemon/src/{wire.rs,lib.rs}`: `wire_braille`, `Core::with_braille`, helper path
    resolution, shutdown.
- **C-3 docs/checklists (tech-writer, after C-1/C-2 strings settle):**
  - `docs/config-reference.md` regenerated, `docs/plan/checklists/braille.md`, keymap `brl+` and
    driver-layer docs, `docs/status.md` and phase-3 ledger updates handled by orchestrator/owner
    (not this ADR's slices unless assigned).
- **Exit:** unit/integration tests with recording `BrailleOut` and scripted helper pass; schema
  7 fixture migrates to 8 and preserves comments; keymap tests cover layering/tombstones/driver
  precedence/KC rules; strings/legacy/deps green; PR-11 en+ru complete.

### 0.4d — Packaging, B1–B3 measurement and acceptance (perf-engineer + test-engineer + release)

- **Owns:** `tools/install-dev.sh`, `tools/release/build-bundle.sh`, `tools/release/build-portable.sh`,
  `docs/release/portable.md`/`gitlab-ci.md` updates for the helper sidecar; `tests/harness/braille`
  perf scenarios; reports under `docs/reports/`; no core code except defects found (fixed in
  follow-up commits).
- **Content:** build/install helper sidecar (host glibc) in dev install and portable bundle with
  documented optional system dependency; B1/B2/B3 measurements on quiet host; helper-stall and
  crash injection; zero-display overhead; real-display checklist executed by the tester/owner
  when hardware exists (otherwise checklist remains the M20 gate); final `/gate`.
- **Exit:** B1–B3 pass; helper packaging works from the portable bundle; secret canary sweep 0
  hits; checklist either passed with hardware or explicitly pending M20 per plan (Q4); reports
  recorded.

## 16. Alternatives considered

| Option | Why rejected / chosen |
|---|---|
| In-process libbrlapi/liblouis FFI via dlopen in the daemon | Chosen against: static-musl portable binary cannot dlopen glibc libs (P-11); a blocking/auth/pathological call cannot be cancelled safely in-process; a C crash kills the reader. The helper gives portability, hard deadlines and crash isolation for a small IPC cost (~0.1-0.3 ms, inside the 5 ms target). |
| Link libbrlapi/liblouis statically into the musl daemon | Chosen against: libbrlapi needs polkit/auth/D-Bus-side dependencies and liblouis tables stay external; building and vendoring both for musl is a large, fragile release change; the helper mirrors how the settings app is an optional sidecar. |
| Pure-Rust BrlAPI protocol client (no libbrlapi) | Chosen against for M10: the protocol includes auth (keyfile/polkit), driver parameter frames, key expansion and driver quirks; libbrlapi is the stable, documented client API and what Orca uses. The helper still isolates us from its blocking/FFI behaviour. Could be revisited later as an optimization. |
| Server-side translation with `brlapi_writeText`/`write` | Impossible for contractions/computer braille: server mapping is 1:1 (P-2); would produce wrong cells for Russian/English literary tables. |
| A pure-Rust braille translator | No maintained crate with Russian and English contracted literary tables of liblouis quality; liblouis-data is already the desktop standard and installed. |
| Braille presented from a second presenter/generator (Orca style) | Duplicated rules drift and cost hundreds of generators (prior art); shared `PresIr` + line models + a brief-only abbreviation table is the gorca model (IH-5). |
| Hardware/BrlAPI status cells | BrlAPI 0.8.6 has no status API (P-3); gorca-rendered reserved cells work on every display; hardware status cells remain brltty's. |
| A separate `[braille]` keymap format/parser | One keymap compiler/layering/learn/help path via `brl+` chords avoids a second binding system; positional routing stays outside chords. |
| One global braille table override only | Mixed-language reading requires per-language choice; the registry + `lang=table` override keeps Russian UI with English Grade 2 opt-in. |
| Separate braille keys with no speech | Display keys run ordinary commands and speak as usual in M10; silence could be added later as a per-key option (Q-B3). |
| Writing partial regions (`regionBegin`/`andMask`/`orMask`) | Full-frame `writeDots` is simpler, matches layout ownership, and avoids multi-row region math on the hot path; frames are small. |
| Keeping the synchronous `BrailleBackend` stub and calling it from the Reader | Violates R3 and B1/B2 budgets; replaced by `BrailleOut` with no legacy wrapper. |
| Updating `PresIr` to carry braille-specific fields | Not needed: `Field.span` and `Redacted` already exist (ADR-0022); braille-specific marks belong in the pure crate; IR stays frozen v1. |

## 17. Consequences

- Positive: braille is isolated from the core by types and a process; speech latency and the
  Reader are unaffected by displays, C libraries or their failures; the portable daemon stays
  portable; tables/abbreviations are data-driven and localisable; routing and keymaps reuse the
  existing epoch/command/keymap machinery; secrets fail closed uniformly.
- Costs: a new crate and a helper binary with a small binary protocol; two process lifetimes and
  watchdogs; an optional runtime dependency on libbrlapi/liblouis (documented, like the settings
  app); status cells occupy text cells because the platform lacks a status API; display keys
  speak unless future options silence them.
- Work: schema 8 bump (one migration, serialized per CF-8), new catalog files/labels, new
  keymap preset and loader branch, config reference/checklist docs, perf harness additions, and
  an owner/tester pass with real hardware at M20.
- Unchanged: ADR-0001 actor/epoch/speech design (Braille actor becomes client + helper), PR-0,
  speech reading rules, `PresIr` v1 shape, existing settings/Control1 boundaries.

## 18. Metrics and gates to validate

| Metric | Target / ceiling | Method |
|---|---|---|
| B1 focus focus change -> BrlAPI write | p99 <= 5 ms target, <= 15 ms ceiling, gorca-side | scripted focus (isolated and rapid/storm, §6.6), virtual display peer timestamps + helper `Show`->`Shown` ack |
| B1 caret move -> BrlAPI write | p99 <= 5 ms target, <= 15 ms ceiling | scripted caret changes in Text Editor/Terminal (isolated and rapid/storm, §6.6) |
| B2 routing key -> cursor moved + re-brailled | p99 <= 5 ms target, <= 15 ms ceiling gorca-side; app `SetCaret` IPC reported separately | injected `vr` Route in Focus/Review/Browse across Text Editor, Terminal, Firefox |
| B3 unplug/replug/brltty restart during L1 | L1 Δp99 <= 0.5 ms; reconnect <= 2 s (explicit key acceptance excluding `RESTARTBRL`; harness unplug/replug 0.033 s); 0 lost/stale speech; 0 daemon restarts | private brltty + virtual display, quiet-host procedure PR-10 |
| Helper stall/crash isolation | speech L1 Δp99 <= 0.5 ms; helper killed/restarted; display recovers <= 2 s; blocked BrlAPI call exits 75 at 1500 ms (after 200 ms `shutdown(fd)`) | SIGSTOP/SIGKILL of recorded helper; scripted slow helper; protocol test for blocked connect |
| Golden liblouis corpus | 100% exact cells and position arrays across the pinned table set (liblouis 3.33.0) | `cargo test -p gorca-braille-brlapi` with liblouis present |
| Translation/cache cost | frame translation p99 <= 1 ms, most frames cache hits (>= 90% on caret/pan loops) | helper counters + perf harness; baseline P-9 microbench |
| Routing accuracy | 0 wrong cell->offset on golden contractions; 0 routes on secret/status/stale cells | golden mapping tests, canary/route counters, matrix above |
| Secret canary | 0 canary occurrences in display cells, helper inputs, cache, logs, explain, diag bundle; 0 cursor moves on secret cells | CH4-style canary sweep over password, X-5, X-6, X-10, terminal secret line |
| Zero-display neutrality | no helper process when disabled; L1 Δp99 within noise when enabled with no display; existing gates K2/K4/L1h/I1/D1 unchanged | process check + perf runs interleaved |
| Hot reload | every `[braille]` key and `report.braille` live <= 100 ms, no restart, no speech interruption | Control1 `set` loop per key |
| Config migration | schema 7 fixture loads/migrates to 8, comments/unknown keys preserved; round-trip | config tests (PR-9/CF-8) |
| Localisation | 100% en+ru keys; 0 literal user-facing strings; abbreviations fallback works | `xtask strings`, catalog tests, en/ru private runs |
| Real-display checklist | all items passed with hardware at M20; per-driver rows recorded as data | `docs/plan/checklists/braille.md` |

## 19. Open questions

- **Q-B1 (owner, default proposed):** default English literary table: uncontracted `en-us-g1.ctb`
  (proposed, plan says contracted optional) or contracted `en-us-g2.ctb`/`en-ueb-g2.ctb`? User
  override exists either way.
- **Q-B2 (owner, Q4):** real display hardware/tester: model, cells/rows, 6/8 dots, key labels;
  needed for the real-display checklist and any per-driver rows; non-blocking for slices.
- **Q-B3 (owner, default proposed):** `braille.verbosity = "brief"` default and display keys
  speaking normal command speech (silent braille navigation deferred)?
- **Q-B4 (owner/release, default proposed):** bundle a host-glibc `gorca-braille-helper` sidecar
  in the portable release (recommended; braille unavailable where glibc libbrlapi/liblouis are
  absent or on musl-only systems) and install path `libexec/gorca/`; or defer the helper to
  native/Debian installs only.
- **Q-B5 (orchestrator/owner):** brltty availability for tests/CI: installing the Debian
  `brltty` package on the live host may also install/start `brltty.service`; the harness only
  runs its own private binary in a namespace. Confirm the test-image/CI install (or provide a
  pinned standalone binary) and the `/live-test` recipe.
- **Q-B6 (owner, default proposed):** status-cell glyph set (`f/b/r/c/p/t/h`, flags
  `x/m/s/>/<`) and default `off`; hardware status cells left to brltty.
- **Q-B7 (owner, default proposed):** flash duration fixed at 2 s (no config key)?
- **Q-B8 (owner, default proposed):** `braille.table` grammar (`"auto"`, bare table = UI
  language, comma `lang=table` list) and user driver tables `[keymap."brl:<driver>".<context>]`;
  confirm no conflict with future extension keymap layers.
- **Q-B9 (owner, default proposed):** add `report.braille` (booleans for lost/restored,
  unavailable, table fallback) and keep `braille.flash` under `[braille]`; schema bump to 8?
- **Q-B10 (owner, default proposed):** prompt-caret routing and `ROUTE_LINE`/line-routing keys
  deferred out of M10 (no-op/counted); state-cell updates on routing? (Status cells are
  re-rendered only when a presentation changes; routing moves within the same presentation.)

## 20. Implementation notes

- None yet (no code change). Slices 0.4a–0.4d (§15) record their reports under `docs/reports/`
  and update this section after landing; the verification log for this ADR is
  `docs/reports/2026-12-21-architect-block040-braille.md`.



