# tests/term: a real gnome-terminal (VTE) in a private session

M6 needs facts about the events a real VTE sends, and a check that the reader works against one. Both run in
**private** sessions only (CLAUDE.md "Live-session safety"): nothing here touches the live compositor, the live
session or a11y bus, the KeyboardMonitor or any running terminal.

```
tests/term/run_real_vte.sh <cmd...>
```

starts two private worlds (as `tests/web/m7/run_m7.sh`): a dbus-daemon with a headless `gnome-shell` on a unique Wayland
socket (the compositor world), and the AT-SPI world of `tests/harness/run-isolated.sh` in which `<cmd>` runs with
`GORCA_VTE_WAYLAND`, `GORCA_VTE_CBUS` and `GORCA_VTE_TOOLS` set. The terminal gets keys from a Mutter RemoteDesktop
session (`tests/web/m7/rd.py`). Teardown signals only the PIDs recorded by the scripts.

| File | What it is |
|---|---|
| `vte_probe.py` | starts `gnome-terminal-server` and a bash window, types scripted sessions, writes every AT-SPI event of the terminal and `GetText(0, -1)` snapshots as JSON lines (`GORCA_VTE_OUT=<file>`); floods (`seq`, `yes`) are counted and their first 24 events recorded |
| `run_real_vte.sh` | the two worlds |

```sh
GORCA_VTE_OUT=/tmp/vte.jsonl tests/term/run_real_vte.sh /usr/bin/python3 tests/term/vte_probe.py
tests/term/run_real_vte.sh target/release/e2e run --label m6-real --only VV --quick \
  --reader daemon:$PWD/target/release/gorca,--impersonate-orca --reader-env GORCA_M6=1 --reader-env GORCA_M6_REAL=1
```

The second command is the VV scenario of `crates/gorca-bench/src/e2e/m6.rs`: the daemon against the real terminal
(typing, readline keys, history, Tab, `yes` and `seq` floods, Ctrl+C), keys going to the reader through the emulated Mutter
and to the terminal through the RemoteDesktop keyboard.

`extensions/ext-vte/tests/fixtures/gnome-terminal-3.56-vte-0.80-session.jsonl` is a trimmed recording of the first
part of a `vte_probe.py` session (gnome-terminal 3.56.2, libvte 0.80.1, Debian 13); `extensions/ext-vte/tests/replay.rs`
replays it through the terminal policy. The facts it records are in `docs/platform/vte-terminal-accessibility.md`
("Measured on a real VTE").

Limits of the rig: a headless seat has no keyboard until a virtual one is used (the script presses one key before the
window exists, otherwise `FOCUSED` arrives with the first key), the first key after a click can be lost, and the
compositor's virtual keyboard now and then drops a key.

## M16: zsh, fish and wide characters

M16 adds a real-VTE corpus for zsh, fish and wide characters. The scenarios are in `m16_scenarios.py`;
`m16_probe.py` runs them one after another, checks the VTE ground truth (prompt lines, caret positions
in the wide and combining scenarios) and records each session as JSON lines. The recordings are copied to
`extensions/ext-vte/tests/fixtures/m16/<scenario>.jsonl` and replayed by
`extensions/ext-vte/tests/m16_replay.rs` (raw events and the ingress T-1 collapse).

```sh
tests/term/run_m16.sh --out /tmp/m16-runs/run1              # all scenarios, ~3 min
tests/term/run_m16.sh --out /tmp/m16-runs/one --only zsh-wide
```

`m16_probe.py` never overwrites an existing `<scenario>.jsonl`; use a fresh `--out` for each run.
Run it from the repository root so `run_real_vte.sh` finds `tests/harness/run-isolated.sh`.

| File | What it is |
|---|---|
| `m16_rd.py` | RemoteDesktop helper: `click`, `key <evdev...>`, `keysym <name>`, `keydown`/`keyup`; refuses to run outside a private compositor bus (`GORCA_M16_*`) |
| `m16_vte.py` | shared driver: starts `gnome-terminal-server` with a chosen shell/config in an isolated workdir and hermetic `HOME`/`ZDOTDIR`/`XDG_CONFIG_HOME`, waits for the AT-SPI terminal, records `snapshot`/`marker`/`key`/`text-changed`/`caret`/`state`/`selection` events; `Ctrl+Shift+U` sends one scalar (GTK Unicode input) |
| `m16_scenarios.py` | 15 scenarios: `bash-wide`, three zsh prompts (bare, colored + right prompt, oh-my-zsh arrow), zsh line editing, zsh menu completion, zsh history + Ctrl+R + multiline, zsh wide typing (with and without `COMBINING_CHARS`), zsh wide output, fish autosuggestion, fish pager completion, fish right prompt, fish multiline/history/search, fish wide typing |
| `m16_probe.py` | runs scenarios in a private session, writes `<id>.jsonl`, `<id>.prereq.txt`, `<id>.log` and `summary.json`, prints a PASS/FAIL table |
| `run_m16.sh` | sources `env.sh` and runs `m16_probe.py` under `run_real_vte.sh` |

Packages: zsh 5.9, fish 4.0.2 and zsh-autosuggestions 0.7.1 were installed with
`sudo apt-get install --no-install-recommends zsh fish zsh-autosuggestions` for these scenarios.

### Limits

- Keys go through Mutter RemoteDesktop. Only keys present in the US keymap can be sent as X11 keysyms;
  non-ASCII characters are typed with GTK's `Ctrl+Shift+U` hex input. A keymap without a key (for example
  `Ctrl+Left` in bare zsh before a `bindkey`) sends its escape sequence as literal characters, which is
  what a terminal without that binding would see too.
- The probe emits one synthetic `{"ev":"key","kind":"unicode-key"}` per scalar for `Ctrl+Shift+U`; the raw
  hex digits and Enter are not emitted as keys, so replay hears the scalar once, not the input method.
- The driver clicks the terminal and presses Home before the first snapshot to spend the first lost key of
  a headless seat, and flushes GLib pending events before each `GetText` read.
- Every scenario is paced by at most ~1 s; keys that VTE handles asynchronously (completion lists, search
  prompts) were checked against the snapshots, not just the speech.
- The M16 gap tests in `m16_replay.rs` are active regression tests; they assert the fixed behaviour
  of the corpus gaps (ghost suggestion, menu/pager candidate, multiline recall, right prompt, search
  UI, oh-my-zsh prompt marker and the zsh `<XXXX>` combining placeholder). Only the diagnostic dump
  remains `#[ignore]`.
