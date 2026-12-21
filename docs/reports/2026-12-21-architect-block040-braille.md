# Block 0.4.0 Braille (M10): design notes and verification log

Date: 2026-12-21. Author: architect. Status: design hand-off for ADR-0009 (Proposed); no code
change. This file holds the platform verification log and slice notes; the decision is
`docs/adr/0009-braille.md`.

## 1. Environment and sources checked

- Host: Debian 13, GNOME 48, Wayland; no braille hardware; `brltty` package not installed; no
  `brltty.service`, no `/etc/brlapi.key`, no `/var/lib/BrlAPI`.
- Installed and used for probes (read-only): `libbrlapi0.8` 6.7-3.1+deb13u5
  (`/usr/lib/x86_64-linux-gnu/libbrlapi.so.0.8.6`), `python3-brlapi`, `liblouis20` 3.33.0-1
  (`/usr/lib/x86_64-linux-gnu/liblouis.so.20.0.21`), `liblouis-data` 3.33.0-1
  (`/usr/share/liblouis/tables`).
- Headers/docs inspected from Debian packages downloaded into `/tmp/brl-adr-debs` and extracted
  only (not installed, not executed): `libbrlapi-dev` 6.7-3.1+deb13u5 (`/usr/include/brlapi*.h`),
  `liblouis-dev` 3.33.0-1 (`/usr/include/liblouis/liblouis.h`), `brltty` 6.7-3.1+deb13u5
  (`/usr/share/doc/brltty/*.README*`, `man1/brltty.1.gz`, `etc/brltty/Input`, driver libs).
- `refs/` is absent (offloaded 2026-12-19); prior-art notes come from
  `docs/reports/2026-10-12-architect-prior-art.md` and existing ADRs.

## 2. Verified BrlAPI facts (0.8.6, headers + symbol table)

- Socket `/var/lib/BrlAPI`, TCP port 4101; `BRLAPI_HOST`/`BRLAPI_AUTH`; default auth
  `keyfile:/etc/brlapi.key+polkit`; `brltty -A auth=none` for test servers.
- No status area API: `brlapi_param.h` line 51 `/* TODO: status area */`.
- Parameters: `DRIVER_CODE=3`, `DEVICE_MODEL=5`, `DISPLAY_SIZE=6` (`{u32 cols, rows}`),
  `DEVICE_IDENTIFIER=7`, `DEVICE_ONLINE=9`, `DEFINED_DRIVER_KEYCODES=23`, `DEVICE_CELL_SIZE=31`.
- Key codes: flags 63-32, type 31-29 (`CMD=0x20000000`), block 28-16, arg 15-0; `ROUTE` block 1
  (0-based cell, top row first); blocks: LNUP 1, LNDN 2, WINUP 3, WINDN 4, TOP 9, BOT 10,
  TOP_LEFT 11, BOT_LEFT 12, CHRLT 19, CHRRT 20, HWINLT 21, HWINRT 22, FWINLT 23, FWINRT 24,
  LNBEG 27, LNEND 28, HOME 29, BACK 30, DISPMD 33, HELP 49, INFO 50, PREFMENU 52, META 80,
  ROUTE_CURR_LOCN 104, REFRESH 127; `ROUTE_LINE` block 24, `ROUTE_SPEECH` block 28;
  `BRLAPI_KEY_SYM_FUNCTION=0xFFBE`.
- Reading: `enterTtyMode(BRLAPI_TTY_DEFAULT, NULL)` gives driver-independent commands;
  `brlapi__readKey(handle,0,&code)` drains; `EINTR` means signal or parameter change, retry;
  `ignoreKeys` hands keys to brltty; ignore sets reset on every `enterTtyMode`.
- Writes: `brlapi__writeDots(handle, dots)` (ISO bytes, size = display cells);
  `brlapi__writeWText(handle, cursor, wchar_t*)` (NUL-terminated Unicode braille, padded/
  truncated, cursor 0 = off, 1 = first cell; `wchar_t` is 4 bytes on Linux). `brlapi_writeWin`
  exists only on Windows; `brlapi__writeWin` is not exported by Linux `libbrlapi.so.0.8.6`.
- Handle API symbols confirmed with `nm -D`: `brlapi_getHandleSize`, `brlapi__openConnection`,
  `brlapi__enterTtyMode`, `brlapi__writeDots`, `brlapi__writeWText`, `brlapi__write`,
  `brlapi__readKey`, `brlapi__ignoreKeys`, `brlapi__acceptKeys`, `brlapi__getParameter`,
  `brlapi__watchParameter`; `brlapi__expandKeyCode` is not exported (use the global
  `brlapi_expandKeyCode` or decode the bit fields directly).
- Server does no translation: header note "Text is translated by the server one to one ... no
  contraction/expansion"; client must use liblouis or similar.

## 3. Verified liblouis facts (3.33.0)

- Python `louis` (`/usr/bin/python3 -I`, system module) used as oracle:
  - `louis.translate([table], text, None, cursor, mode=4)` returns `(out, inPos, outPos, cursorOut)`;
    `dotsIO` output widechar is `0x8000 | mask`; `ord(c) & 0xFF` is the ISO cell byte.
  - `en-us-g2.ctb`, "Hello world, the quick brown fox." (35 chars) -> 25 cells; cursor 6 -> 7;
    `inPos` = `[0,0,1,2,3,4,5,6,6,11,...]`; `outPos` = `[0,2,3,4,5,6,7,7,7,7,7,9,...]` (example
    mapping for contraction routing tests).
  - `ru.ctb`, "Привет мир": first cell `0x4F` = `0x0F | 0x40` (п + dot 7 capital); 10 chars ->
    10 cells. `ru-litbrl.ctb` gives 1:1 cell mapping.
- Header `/usr/include/liblouis/liblouis.h`: `widechar` is `unsigned int` (4 bytes on Debian;
  query `lou_charSize()`); `LOU_DOTS=0x8000`, `LOU_DOT_1..8 = 0x01..0x80`, dots 9-15 virtual;
  modes `noContractions=1`, `compbrlAtCursor=2`, `dotsIO=4`, `compbrlLeftCursor=32`, `ucBrl=64`,
  `noUndefined=128`; `lou_translate` has `outputPos` (inlen), `inputPos` (outlen), `cursorPos`.
- Table files present and probed:
  `ru-litbrl.ctb`, `ru-litbrl-detailed.utb`, `ru.ctb` (index "Russian, computer", display name
  "Russian computer braille"), `ru-ru-g1.ctb`, `ru-compbrl.ctb` (header: program-source
  alternative literary table, not computer braille), `ru-letters.dis`, `ru-unicode.dis`;
  `en-us-g1.ctb`, `en-us-g2.ctb`, `en-ueb-g1.ctb`, `en-ueb-g2.ctb`, `en-us-comp8.ctb`,
  `en-us-comp6.ctb`, `en-gb-comp8.ctb`, `en-gb-g1.utb`, `en-GB-g2.ctb` (capital GB), `en_US.tbl`.
  `en-gb-g2.ctb` (lowercase) does not resolve.
- Timings (Python `louis.translateString`, 2000 iterations; includes Python call overhead):

| Table | Text length | Cells | p50 (µs) | p99 (µs) |
|---|---|---|---|---|
| `ru-litbrl.ctb` | 53 | 53 | 28.17 | 43.38 |
| `ru.ctb` | 53 | 53 | 6.19 | 6.89 |
| `en-us-g1.ctb` | 64 | 66 | 12.70 | 14.24 |
| `en-us-g2.ctb` | 64 | 45 | 20.71 | 22.18 |
| `en-us-comp8.ctb` | 44 | 44 | 5.43 | 6.10 |
| `en-us-g1.ctb` | 500 | 500 | 79.02 | 88.43 |
| `en-us-g2.ctb` | 500 | 300 | 89.16 | 98.26 |

## 4. brltty 6.7 facts (docs from package, not executed)

- `Virtual.README.gz`: Virtual Braille Display driver `vr`; display peer sends first
  `cells <columns> [rows]` (rows default 1), `quit`, `<BasicCommand> [state]` (BRL_CMD names),
  `<CellCommand> <number>` (1-based, top row first), `<KeyCommand> [number]` (e.g. `Function 3`);
  driver sends braille dots, visual string, status dots, attributes; protocol is unauthenticated
  -> private socket/namespace only.
- `brltty(1)` options: `-b/--braille-driver`, `-d/--braille-device` (`server:/path`), `-x`
  screen driver, `-A/--api-parameters` (`auth=none`), `-n/--no-daemon`, `-P/--pid-file`,
  `-L/--log-file`, `-F` preferences file.
- Driver list includes `ba` (BrlAPI), `no`, `vr` (virtual), `xw` (X11, in `brltty-x11`),
  `fs`, `bm`, etc. `BrlAPI.README`: `-b ba` lets a second brltty attach to another brltty.

## 5. Release/system constraints checked

- `docs/release/portable.md`: portable release `bin/gorca` is static musl, no shared libraries,
  cannot dlopen glibc libs; libxkbcommon was statically linked for that reason; the settings app
  and helper extension are sidecar files with system dependencies. `docs/release/gitlab-ci.md`
  bundle layout lists `bin/gorca` + sidecars.
- Therefore ADR-0009 uses a host-glibc `gorca-braille-helper` sidecar (same package as
  `gorca-braille-brlapi` lib) that dlopens `libbrlapi.so.0.8` and `liblouis.so.20`; the static
  daemon never links them. Optional system dependency for the alpha bundle (Q-B4/Q-B5).

## 6. Workspace facts relevant to the slices

- `gorca-braille-brlapi` is already in `CONCRETE` in `xtask/src/deps.rs`; only the daemon may
  depend on it (rule 3). It is not in the legacy-context list? `xtask/src/legacyrule.rs:103`
  lists `crates/gorca-braille-brlapi/` in `CONSUMERS`.
- `gorca-config` is pure (deps `toml_edit`, `thiserror`, `arc-swap`, `gorca-i18n`); `SCHEMA = 7`,
  migration chain `MIGRATIONS` in `load.rs:111-166`; `classify()` default-denies unknown
  sections to Base/private, so `[braille]` needs an explicit branch (ADR §9.1).
- `gorca-config/src/load.rs:793-800` currently ignores `[keymap."app:<id>".<ctx>]` with a
  diagnostic; `[keymap."brl:<driver>".<ctx>]` is new parsing (ADR §10.3).
- `gorca-output-api` stub types (`BrailleBackend`, `BrailleCaps`, `BrailleRegion`, `BrailleError`)
  are referenced only by `gorca-braille-brlapi` and `gorca-core/src/chooser/present.rs` tests
  (grep verified); they are removed in 0.4c.
- `crates/gorca-core/src/chooser/present.rs:221-228` `braille_regions()` and `:322-347` tests are
  the only existing braille behaviour; replaced by `render_braille` tests.
- `gorca-core/src/reader.rs:182-317, 379-395`: `ReaderMsg`/`ReaderEffect`/`ReaderSenders`/
  `ReaderInbox`; adding `ReaderMsg::Braille`, `ReaderSenders.braille` and `ReaderEffect::Braille`
  follows the existing `with_cues`/`with_speech` pattern (`runtime.rs:525-540`).
- `gorca-input-api`: `Modifiers` has GORCA virtual bit; no BRAILLE bit yet; `KeyRef::{Code,Sym}`
  only; `CompiledKeymap` has six tables and no driver layers.
- Catalog: `crates/gorca-i18n/catalog/{en,ru}/` has 12 `.msg` files; no `braille.msg`; build.rs
  generates `MsgId` from English keys; PR-7 `xtask strings` scans crates.

## 7. Slice hand-off summary (see ADR §15 for exact paths/exits)

| Slice | Content | Depends | Parallel notes |
|---|---|---|---|
| 0.4a | `gorca-braille` pure crate, workspace/xtask lists, golden layout/proto/state tests | none | starts wave 1 |
| 0.4b | helper bin, dlopen FFI, liblouis translator, BrlAPI loop, reconnect SM, golden corpus, private `vr` harness | 0.4a; brltty in test env (Q-B5) | C-1 of 0.4c can run beside it |
| 0.4c | C-1 config/keymap/input/i18n; C-2 present/output-api/reader/service/daemon; C-3 docs | 0.4a (C-1); 0.4b (C-2) | C-1 files disjoint from 0.4b; C-2 after 0.4b |
| 0.4d | helper sidecar packaging, B1–B3 quiet-host measurements, canary, real-display checklist | 0.4c | final acceptance |

## 8. Open items for the orchestrator

- Q-B5: test/CI needs the Debian `brltty` **executable**; do not let its systemd service touch
  the live host. The harness should run a private binary in an unprivileged user+network
  namespace (`unshare -Urn`, loopback up, `BRLAPI_HOST=127.0.0.1`, brltty `-A auth=none
  -b vr -d server:<private-sock> -x no -n -P <pid> -L <log>`). Exact recipe and `vr` dots line
  format are verified in 0.4b; fallback is a private mount namespace hiding `/var/lib`.
- Q-B4: bundle the glibc helper sidecar (or limit braille to native installs).
- Owner Q-B1/Q-B3/Q-B6..Q-B10 defaults are in ADR §19; they do not block 0.4a.
- ADR-0001 §11 rule 6 amendment for the helper's FFI modules (file-level `unsafe` allow with
  `// SAFETY:`), and workspace layout additions (`gorca-braille/`, helper bin), are recorded in
  ADR-0009 §3 and should be carried into ADR-0001 when it is next amended.
