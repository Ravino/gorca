# Terminal secrets and third-party plugins, design B: "never deliver"

Status: competing design (B), 2026-10-27. Counterpart: design A, "detect and pause" (ADR-0031 r2 §2.11.5 as
written). Scope: T3 and T3-trusted plugins (ADR-0026 §2.7, ADR-0031 §2.5) whose application scope contains a
terminal. First-party plugins and the core are out of scope and unchanged.

## 1. Threat model

- **Adversary:** a user-trusted third-party WASM plugin (one of possibly hundreds; at most 8 active per scope,
  SC-7) that is malicious or later becomes so. It runs any code inside its sandbox, may collude with other
  plugins of the same author, and is assumed to gain an exfiltration channel eventually (0.10 has no `net`,
  but a guarantee that rests on "it cannot send it anywhere yet" is not a guarantee).
- **Asset:** a secret typed into any terminal-hosted program: sudo, su, passwd, ssh password and passphrase,
  `read -s`, pinentry-curses/tty, `mysql -p`, remote prompts inside ssh, tmux, screen, containers and serial
  consoles.
- **Goal:** the plugin learns none of the characters, none of the length and none of the per-key timing.
  Total entry duration is the only quantity B bounds rather than removes (§5); a pull-only setting removes it.
- **Out of threat (for A and B alike):** a secret the user renders as ordinary content: typed at a shell prompt
  by mistake, passed as an argument (`mysql -pSECRET`), printed by a program (`cat .env`). The screen shows it to
  every reader; no prompt detector sees it either. Mitigation is a first-party user command (§8, PH-1). Same-user
  native malware (it can read the pty directly) and the core itself are also out of scope.

## 2. Mechanism

The observation behind B: **with echo off, the secret never exists on the screen**, and since AP-5 a T3 plugin
never receives key events. The only things left to remove are (a) channels that are not the rendered screen and
(b) the *timing* with which the screen changes. B therefore does not ask "is this a password prompt?". It defines
one narrow view, the **terminal view**, and makes it the only thing a T3 plugin in a terminal scope can observe.

- **TV-0 Terminal scope.** An application scope is a *terminal scope* when it contains a node with role
  `terminal`, or its identity is on `terminal.apps` in `gorca.system-scopes` (terminals that do not expose the
  role). The predicate is structural and fails closed; it never looks at prompts, processes or echo.
- **TV-1 Snapshot only.** Every T3 read of a terminal node (`text`, `view-node`, `subtree`, W- and R-lane
  `requests`) is served from the last **released snapshot**, never from live text. A snapshot is built from the
  core's terminal mirror (ADR-0018 `LineLog` committed rows plus the visible grid). T3 receives no text-change
  or caret event, no delta finer than "rows changed between two releases", and no typing echo.
- **TV-2 Grid release.** Snapshots of the whole scope (terminal nodes *and* every other node: tab labels,
  window titles set by programs, bells, menus) are released only on a fixed grid of period **G** (default
  1000 ms, aligned to a monotonic epoch counter), and only when the scope changed and has been quiet for Q =
  150 ms or a grid tick has passed since the first unreleased change. Release times are a function of the grid,
  never of key events. `derive` is triggered only by a release (amends AP-2).
- **TV-3 Quantised time.** Every time source of a T3 instance bound to a terminal scope ticks on the grid:
  `now-ms` returns `epoch × G`; timers fire only on grid ticks (period rounded up to a multiple of G);
  `reactor.deliver` of request replies, `settings-changed`, fact admission and `storage` commits happen at
  releases. A package matched to a terminal scope matches only terminal scopes (MV-10), so none of its
  instances, which share one storage directory, holds a finer clock.
- **TV-4 Mask runs (the one content rule).** Some programs echo one mask glyph per key (sudo `pwfeedback`,
  `systemd-ask-password --echo=masked`, which is its default). Two content transforms, applied when a snapshot
  is built, with no state that pauses anything:
  - **MR-1** A maximal run of mask glyphs (`terminal.mask-glyphs`: `*`, U+2022, U+25CF, U+2217) that ends at the
    cursor is cut from the snapshot, and the snapshot's cursor column is reported at the start of the run.
  - **MR-2** A run of 4 or more mask glyphs that grew at the cursor one glyph per change (the host sees every
    change; the plugin does not) is rewritten to exactly 8 glyphs in every later snapshot, scrollback included.
  Both fail toward over-redaction: a typed `ls *` is withheld until Enter, a typed `echo ****` reads as eight
  stars to plugins. Neither is a mode, so neither can be "in the wrong state".
- **TV-5 No input power, no per-key wakes.** Unchanged and kept: no keys (AP-5), no T3 bindings in a terminal
  (AP-3), no O-3 warm in a terminal (AP-4); O-1 and O-2 warms only.
- **TV-6 Pull on command.** A T3 command the user runs (core actions menu or command list, ADR-0028 L4) gets a
  fresh snapshot built at invocation, with TV-4 applied. Its timing is the user's choice, not the secret's.
- **TV-7 Strict mode (setting).** `plugins.terminal_delivery = grid | pull` (default `grid`). Under `pull`,
  only TV-6 snapshots exist: no releases, no `derive` on content, entry duration not observable at all.

```rust
// gorca-plugin-host::termview (paper only), one per terminal scope, owned by the app actor
pub struct TermView { epoch: u64, released: Arc<Snapshot>, pending: Pending, mask_runs: MaskRuns }
pub enum Pending { Clean, Dirty { first_change_epoch: u64, last_change: Instant } }
pub struct Snapshot { epoch: u64, nodes: Vec<TermNodeView>, others: S0ScopeView }
pub struct TermNodeView { rows: RowWindow, attrs: RunAttrs, cursor: (u32, u32), changed: RowRange }
```

| State \ Event | scope change (any node) | grid tick, quiet ≥ Q | grid tick, not quiet but change older than G | user command | scope closes |
|---|---|---|---|---|---|
| `Clean` | → `Dirty` | stay | stay | pull snapshot (TV-6), stay | drop |
| `Dirty` | stay (update `last_change`) | release, → `Clean` | release, → `Clean` | pull snapshot, stay | drop |

Invariants: **IB-1** a T3 instance in a terminal scope observes only released or pulled snapshots and
quantised time; **IB-2** a release happens only at a grid tick; **IB-3** every snapshot passed MR-1/MR-2;
**IB-4** no T3 code is dispatched by a key event in a terminal scope (only by releases, O-1/O-2, commands).

## 3. Data that reaches a T3 plugin in a terminal scope (exhaustive)

1. `attach` context: verified `app-info`, scope kind `terminal`.
2. Per release: epoch number; for each terminal node: a row window (visible grid plus up to 500 committed
   scrollback rows with absolute row numbers), per-run text attributes (colours, bold, underline), cursor
   position *at release*, surface kind (scrolling or grid), changed row range since the previous release.
   All after MR-1/MR-2.
3. Per release: S0 values and structure of the scope's other nodes (tabs, header bar, menus, find bar,
   dialogs) under the usual permissions (`read-names`, `read-text`); secret nodes absent (AC-1).
4. `derive` batches (≤ 64 dirty nodes) and `removed` batches, at releases.
5. Own settings; `settings-changed` at a release.
6. Command id plus a pulled snapshot when the user runs one of its commands.
7. Quantised `now-ms`; timer ticks on the grid; request replies at releases.
8. Warm calls O-1 (load) and O-2 (scope entry).

**Never:** key events, key text, modifier state, caret or text-change events, live text, sub-release deltas,
typing-echo results, process or pty information (foreground program, tpgid), a finer clock, any signal derived
from "a credential prompt is active" (no such signal exists in B).

## 4. What leaks and what does not

| Secret property | echo off (sudo, su, ssh, `read -s`, pinentry-tty) | masked echo (`*` per key) | shown by mistake |
|---|---|---|---|
| Characters | **none**: never on screen, never a key event | **none**: glyphs carry no characters | leaks (out of threat, PH-1) |
| Length | **none**: no screen change per key | **none** for length ≥ 4 (MR-1 while typing, MR-2 after); a 1-3 char secret leaks "shorter than 4" | leaks |
| Per-key timing | **none**: no event per key reaches the view | **≤ G resolution**, and the count per release is withheld by MR-1, so releases reveal only "still typing" | n/a |
| Total entry duration | **≤ log2(1 + Dmax/G) bits**, only if the scope has another tick source (§5); 0 under `pull` | same | n/a |
| Correct or wrong password | 1 bit, rendered by the program ("Sorry, try again") | same | n/a |
| Remote / tmux / container prompts | same as local: nothing is keyed on processes | same | same |

## 5. Side channels

- **Entry duration (the bounded residual).** The release that carries the program's reply after Enter is
  later when the user types longer. Any push delivery leaks this given a clock; B's plugin has no clock in a
  terminal scope (TV-3), but periodic content (a `watch` or progress bar in another tab) is a tick source of
  resolution G. Bound: the plugin learns ⌊D/G⌋ for entry duration D, at most log2(1 + Dmax/G) bits: 3.5 bits for
  Dmax = 10 s at G = 1 s, mostly typing speed rather than length. `pull` makes it 0. Design A does worse here:
  its pause and resume edges *are* the start and end of entry, delivered at event resolution unless A also
  quantises resumption, which is B's mechanism.
- **Masked echo.** Covered by MR-1/MR-2; residual: secrets shorter than 4, and glyphs outside the closed list.
- **Cross-scope CPU contention.** A plugin in a browser scope with a millisecond clock could try to see the
  core's per-key work while focus is in a terminal. Core key handling is microseconds on different threads than
  the background T3 worker; with a 1 ms clock and 50 ms timer floor this is near zero, but unmeasured (TB-5).
- **Collusion.** Same package: MV-10 keeps all its instances on the grid. Different packages: no shared state
  except published facts inside one scope, which are themselves released on the grid.
- **Scheduler state.** No O-3 warm in a terminal (AP-4), so SPS warm counts carry no key timing (CC-3 residual
  unchanged elsewhere).
- **Not channels:** fuel (deterministic), speech output (not observable by plugins), the pty (never read by
  plugins or the core), clipboard and network (absent in 0.10).

## 6. Cost to plugin usefulness

| Terminal plugin use | Under B | Note |
|---|---|---|
| Prompt navigation (marks, jump to previous prompt) | yes | prompt regex on released rows; marks are facts on absolute rows |
| Output parsing (compiler errors, test failures, `file:line`) | yes, ≤ G + Q late | output parsing is never per key |
| Semantic zones (command / output / error zones, categories for quick nav) | yes | OSC 133 is not exposed by VTE over AT-SPI; zones are inferred either way |
| Error highlighting and attributed announcements ("build failed") | yes, ≤ G late | output rate already 1 per 2 s (M-1) |
| Progress and long-running job summaries | yes, 1 Hz | adequate |
| Commands on demand ("read last error", "copy last output path") | yes, immediate (TV-6) | |
| Per-keystroke assistance (inline completion hints, live command-line linting) | **no** | needs per-key delivery, which is exactly what B forbids |
| TUI helpers (mc, htop, mutt) reacting to each arrow key | degraded to ≤ G | TUI polish is first-party K3 (AP-6) anyway |
| Plugin key bindings in the terminal | no (unchanged, AP-3) | commands via the actions menu |

The lost class (per-key assistance) is also the class that would see echoed secrets shown by mistake at key
resolution, so B forbids nothing the threat model does not already make dangerous.

## 7. Cost and complexity

- **Adds** (one crate module, host side): `TermView` snapshot publisher and grid scheduler per terminal scope;
  MR-1/MR-2 over the mirror's change stream; a quantised `diag`/`timers`/delivery shim for instances bound to a
  terminal scope; MV-10 validator rule. Memory: one snapshot per terminal node (≈ 500 rows, tens of KiB).
  CPU: ≤ 1 snapshot build per terminal per second from the core's existing mirror; the 10 k events/s storm
  (G-25) costs T3 nothing by construction.
- **Removes** (relative to ADR-0031 r2): the `TermCred` state machine, the NE dependency on the ADR-0007
  echo correlator, the helper `FG` request (less helper attack surface, no `/proc` walking on every Enter), the
  `credential-programs` list and its maintenance, the all-tabs pause (QL-13) and the ssh question (QL-14).
- **Correctness for normal use:** nothing pauses, so no false positives (vim normal mode, `less`, games and
  key-driven TUIs produce keys without insertions and would trip a no-echo detector) and no stale facts after a
  missed resume. First-party behaviour is untouched.
- **Where A fails (for the comparison only):** FG cannot see sudo inside tmux/screen (the server is not a child
  of the terminal), ssh, containers, `flatpak-spawn --host` or toolbox; NE fires only after the first
  non-echoed key (TM-9: "0 after the second key"), and misreads masked echo as echo; pause/resume edges leak
  duration (§5); every miss is a full leak, every false positive a correctness cost on all tabs.

## 8. Changes to ADR-0031

1. Replace §2.11.5 (SS-5, NE, FG, `TermCred`) with "Terminal view" TV-0..TV-7, IB-1..IB-4 and the table of §2.
2. §2.11.3: delete the SS-5 row; terminal scopes are `Ordinary` for T3 under TV rules. `scopes.toml`: drop
   `terminal.credential-programs`, add `terminal.apps` and `terminal.mask-glyphs`.
3. AP-2: "`derive` in a terminal scope is triggered only by a TV-2 release". AP-3, AP-4, AP-5 unchanged.
4. New MV-10: a package whose `apps` selectors match a terminal identity may not also match non-terminal scopes
   or URLs (checked at `check`, `trust`, activation).
5. New PH-1 (first-party core command, default chord unbound): "privacy hold" pauses all T3 plugins on the
   focused application until released; covers secrets shown by mistake, which neither design detects.
6. Invariants: replace I-L10 by IB-1..IB-4; I-L4's "(until 12h) contains no terminal node" stays for 12g.
7. Slice 12h becomes "terminal view" (no helper change). Gates G-26..G-28 become:
   **TB-1** transcript independence: 1 000 runs each of sudo, su, `read -s`, ssh (local sshd fixture), sudo in
   tmux, sudo in a container, pinentry-tty, with random (all wrong) secrets of length 1-32 and a *fixed* key schedule: the
   byte transcript of everything every T3 instance receives is identical across secrets;
   **TB-2** masked echo (`pwfeedback`, `systemd-ask-password`): transcripts identical for lengths 4-32;
   **TB-3** with random key schedules, transcripts differ only in release epoch numbers;
   **TB-4** releases at grid ticks ± 1 ms p99; usefulness fixture (compiler-error zones plugin) facts within
   G + Q + 50 ms p99; keypress ΔP99 ≤ 0.3 ms with 8 plugins on a terminal (XP-2);
   **TB-5** an adversarial browser-scope plugin with a 1 ms clock detecting keypresses in a focused terminal:
   AUC ≤ 0.55.
8. QL-13 and QL-14 are withdrawn; new owner questions: **QB-1** default G (1000 ms recommended; 500 ms halves
   facts latency and adds one bit of duration); **QB-2** default `terminal_delivery` (`grid` recommended,
   `pull` for users who want zero duration leak).

**Comparing A and B fairly** needs no bake-off of implementations: both designs can be run against the TB-1..TB-3
transcript harness (B passes by construction, A must pass it for its detection misses: tmux, container, masked
echo) and a false-pause corpus (vim, less, mc, games) on which B has nothing to measure.
