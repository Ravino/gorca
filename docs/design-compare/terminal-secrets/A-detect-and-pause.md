# Terminal secrets, design A: detect and pause

Status: competing design (A) for ADR-0031 QL-13/QL-14, 2026-10-27. Author: architect.
Compares with design B ("never deliver"). Refines ADR-0031 r2 §2.11.5 (SS-5) and amends ADR-0026 §2.4.8 (P-2).

## 1. Threat model

- **Adversary:** a T3-trusted third-party plugin (ADR-0031 §2.5) matched to a terminal application, or to an
  application that hosts a terminal (an IDE with a pty). It is user-trusted, so it may be malicious after an update
  the user re-trusted, or compromised. It runs every lane ADR-0026 gives T3: W lane (S0 reads, no clock), R lane
  (published reads, `cursor`, `timers` ≥ 50 ms, `diag.now-ms` at millisecond resolution, `requests`).
- **Asset:** a secret typed in a terminal: its characters, its length, and the per-key timing of its entry.
- **Not the adversary:** the program behind the pty and the remote host. They can cause false positives (a fake
  prompt pauses plugins, harmless) but are not trying to leak the secret to a plugin. The plugin cannot type into
  the terminal outside a user-run command (ADR-0026 AC-3), and commands are refused while paused, so it cannot
  influence any detection signal.
- **Out of scope for every design:** secrets the program echoes in plaintext without a recognisable prompt
  (`mysql -pSECRET`, `export TOKEN=...`, keys typed ahead before the program turns echo off: the kernel echoes them
  in plaintext), and side channels outside gorca (the plugin has no network, files or clock beyond §2.3 of
  ADR-0026).

## 2. Mechanism

### 2.1 Facts verified for this design (2026-10-27, Debian 13 host, private ptys only)

- A same-uid process that is not on the pty's session can open the slave (`/dev/pts/N`, owner rw) with
  `O_RDONLY|O_NOCTTY|O_NONBLOCK|O_CLOEXEC` and read its termios with `tcgetattr`; opening does not make it a
  controlling tty, and the master's view equals the slave's. Python measured ~100 µs per open+ioctl+close (C will be
  a few µs). `TIOCGPGRP` on such an fd fails with `ENOTTY` (errno 25): the foreground group must come from
  `/proc/<pid>/stat` `tpgid`, as r2's `FG` does. `kernel.yama.ptrace_scope = 3` on this host, so `pidfd_getfd` of the
  terminal's master (and packet-mode `TIOCPKT_IOCTL` notifications) is impossible and not proposed.
- Termios at the prompt (sampled from a second fd): `bash read -s`, Python `getpass`, `passwd` (PAM): **ECHO off,
  ICANON on**. An interactive `bash` (readline) at its prompt: **ECHO off, ICANON off**. So "echo off" alone is true
  at every shell prompt, vim and less; "canonical and no echo" is the password signature. From source (not in
  `refs/`, verify V-6): OpenSSH `readpassphrase`, Go `x/term.ReadPassword`, Rust `rpassword` keep ICANON;
  sudo `pwfeedback` and curses prompts switch to cbreak/raw and echo a mask.
- `contrib/systemd/gorca.service` has no `PrivateDevices=`, so the daemon can open `/dev/pts` itself; the `/proc`
  walk stays in the identity helper (outside the mount namespace, `docs/reports/2026-10-26-linux-platform-identity-helper.md`).

### 2.2 Signals

All signals are computed by the core or the helper from data no plugin can write. Names and patterns are data in
`gorca.system-scopes` (`scopes.toml`, `[terminal]`), never in core.

| Id | Signal | Source | Fires | Clears |
|---|---|---|---|---|
| **TE** | a user-owned pty in **canonical no-echo** (`!ECHO && ICANON`) | sweep of `/dev/pts` (uid = ours, held by a live process seen by the last `/proc` scan) | on the sweep that sees it | sweep sees ECHO or the pty gone |
| **CP** | credential process: a `gate-programs` member (`sudo su doas pkexec login run0`) **with no child yet** (pre-exec = authenticating) in a pty's foreground group; an `auth-programs` member (`passwd chsh chfn kinit cryptsetup ssh-add ssh-keygen`) in it; any `pinentry-curses`/`pinentry-tty` process of the user (it runs under `gpg-agent`, not on the pty's session) | helper `CP`: per pty, cached session leader → `tpgid` → group members' `Exe` evidence and `/proc/<pid>/task/*/children` | scan result | next scan clean |
| **NE** | a printable key in a focused terminal node had **no effect at all**: no text change and no caret move anywhere in that node within `T_ne` | core typing-echo correlator (ADR-0007) | at `T_ne` | the next key with an effect, or Enter followed by output |
| **ME** | **mask echo**: a printable key whose echo is a *different* character from `mask-chars` (`* • ● ·`); the correlator knows the keysym, so typing a real `*` is not ME | correlator | on the echo | a key whose echo is itself, or newline |
| **PT** | prompt text: caret at the end of a line that arrived as output (not typed) and matches `prompt-patterns` (localised: password, passphrase, PIN, verification code, пароль, ...) | core, on the caret line it already reads | on that output | newline on that line |
| **MAN** | user command "secure input" (core chord, works in focus mode) | core | on command | next Enter whose following key echoes, or focus leaves the application |
| **UNK** | a sweep or scan failed or missed its deadline (5 ms sweep, 50 ms scan) for 50 ms | core | fail closed | next good result |

`T_ne` = 150 ms locally; in **Remote mode** (§2.5) `max(150 ms, 3 × median echo latency of the last 32 keys)`,
capped at 1 s. r2's NE ("no text insertion") is replaced because in vim, less, htop and mutt most printable keys
insert nothing; requiring *no effect at all* reduces NE there to keys the application ignores.

Triggers (only while at least one T3 plugin is active in a terminal-class scope; zero cost otherwise): a sweep
before releasing any gated datum (§2.3), on every key in Clear, on focus entry; a `/proc` scan on focus entry,
100 ms and 500 ms after Enter, on any TE-observed termios change of a pty (targeted: that pty only, ~50 µs), and
at 1 Hz while a terminal-class scope is focused. **While in Entry, sweeps and scans run on a fixed 100 ms cadence,
never per key** (§4, S-4).

### 2.3 The release gate

Every datum a T3 instance of a terminal-class scope could observe (event-derived dirty node, text or caret
change, `cursor`, `requests` reply, timer tick, reactor delivery) passes one gate per scope.

- **G-1** A datum is released only when (a) a sweep that **started after the datum arrived** read Clear for every pty
  attributed to the scope (§2.4); (b) if the datum arrived within `T_ne` after a key press in that scope, the
  correlator has classified that key as "effect, not mask"; (c) PT, MAN and UNK are clear. For an echoing key the
  release follows the echo by one sweep (sub-millisecond); no fixed hold exists.
- **G-2** Entry: no T3 code runs for the scope: no `derive`, no tick, no delivery, no warm (any occasion), output
  dropped, T3 commands refused by the core with a spoken "paused during password entry". Held data are discarded;
  their nodes stay dirty.
- **G-3** Resume: at the first point of a per-scope 1 s grid (random phase, fixed for the scope's life) that is at
  least 1 s after Clear **and** at least 3 s after Entry began. The plugin gets one coalesced batch of final
  states, no intermediate ones, and at most one tick per armed timer.
- **G-4 Redaction** of every T3 text read in a terminal-class scope: **R-1** the span from the caret at Entry to the
  line end at Clear is recorded (keyed SipHash of the line with a per-session key, row offset from the bottom; 64
  per scope, memory only) and returned as removed text (not replaced by a fixed-width mask); **R-2** stateless: a
  PT-matching prefix followed by a run of `mask-chars` loses the run. R-1 also protects secrets echoed in plaintext
  at a recognised prompt (OTP codes).
- **G-5** Fail closed: a held datum is never released on timeout; UNK enters Entry.

```rust
// gorca-plugin-host::sysscope (paper), one per terminal-class scope
pub enum TermCred {
    Clear,
    Entry { since: Instant, signals: SignalSet },            // SignalSet: bitset of TE, CP, NE, ME, PT, MAN, UNK
    Draining { since: Instant, resume_at: Instant },        // all signals clear, waiting for G-3
}
```

| State \ event | any signal fires | all signals clear | `resume_at` reached | focus leaves the app | scope closes |
|---|---|---|---|---|---|
| `Clear` | `Entry{since: now}` | stay | — | stay | drop |
| `Entry` | add signal | `Draining{resume_at = grid(max(now + 1 s, since + 3 s))}` | — | stay (MAN cleared) | drop |
| `Draining` | `Entry{since}` (old `since`) | stay | `Clear`, release batch | stay | drop |

### 2.4 QL-13: which scopes pause

Decision: **per application, all of its tabs; never per tab.** AT-SPI exposes no tab-to-pty mapping (VTE's
accessible carries none), so per-tab is not implementable, and guessing would be a false negative.

- A pty is **attributed** to an application when its session leader descends from one of the application's
  processes (group key, `proc.rs:25`). Entry on an attributed pty pauses every T3 scope of that application group,
  document scopes included (an IDE whose pty host is a child).
- A pty that is **unattributed** (tmux/screen server, `ptyxis-agent`, a `sudo use_pty` inner pty, `pinentry-curses`)
  pauses only the **focused** terminal-class application, re-evaluated on every focus change: keys reach only the
  focused application, so an unanswered `sudo` in a detached tmux pane cannot stall other terminals. When the user
  focuses a window showing it, that application pauses.
- NE, ME, PT and MAN belong to the focused terminal node's application.

A terminal-class scope is an application scope that has exposed a `terminal` role node (sticky), or that has an
attributed pty.

### 2.5 QL-14: ssh

Decision: **`ssh` stays off the credential lists** (agrees with r2): a remote session is not a prompt, and pausing
it would make T3 terminal plugins useless for remote work. A new `remote-programs` list (`ssh mosh-client telnet
docker podman kubectl toolbox distrobox-enter machinectl virsh minicom picocom`) in the foreground group puts the
scope in **Remote mode**, whose only effect is the adaptive `T_ne` and an `explain` line. The local client's own
prompts (password, passphrase, host-key confirmation) are canonical no-echo and are caught by TE. Remote prompts
are caught by NE (no echo), ME (mask echo, any prompt text) and PT; a remote prompt that does neither is the residual
risk in §3. An owner option `terminal.remote_t3 = "guarded" | "paused"` (default `guarded`) pauses T3 for the whole
remote session for users who want B's guarantee there.

## 3. Data that reaches T3 plugins in a terminal-class scope (exhaustive)

| State | Reaches the plugin | Never reaches it |
|---|---|---|
| `Clear` | S0 values and structure of the peer's nodes (role, name, states, props, attrs, cached text after G-4); `derive` on structure, name, state and attribute changes only (AP-2), after G-1; R lane: published values, `focus`, `cursor`, `requests` replies, timer ticks, `now-ms` (1 ms), `settings.get`, commands the user runs; warms O-1, O-2 only (AP-4) | key events and keysyms (AP-5), key timestamps, the echo stream, speech output, termios, process lists, which signal fired |
| `Entry`, `Draining` | nothing: no code runs (G-2) | everything |
| at resume | one batch of final states; text with R-1/R-2 spans removed; one tick per due timer | intermediate states, event counts, per-key times |

What the plugin can infer: that a pause happened, its duration rounded to the 1 s grid with a 3 s floor, the prompt
line (printed before Entry) and the program's response after it (for example "Sorry, try again").

## 4. False negatives, false positives, side channels

| # | Case | Signals | Outcome |
|---|---|---|---|
| FN-1 | Remote prompt with no echo (ssh → remote sudo) | NE after the first key | nothing leaks: no echo exists; the Enter time leaks only via the pause (S-1) |
| FN-2 | Remote or local prompt with a mask | ME on the first key; PT if worded | if the first typed character equals the mask (`*`), that one key is released: 1 key and its time |
| FN-3 | Remote prompt that redraws a fixed-width field or prints a spinner per key, unworded | none (effect seen, no mask, no pattern) | **leaks per-key timing**, length only if the redraw reveals it; MAN or `remote_t3 = paused` |
| FN-4 | Custom local program reading in raw mode with no echo and no mask (e.g. a Node prompt) | NE | as FN-1 |
| FN-5 | Curses password box with a mask (nmtui, whiptail, dialog, mc) | ME | as FN-2 |
| FN-6 | Inner pty owned by another uid (`sudo use_pty` → `sudo mysql -p`), container or flatpak devpts | TE blind; NE, ME, PT | as FN-1/FN-2; V-4, V-5 |
| FN-7 | Terminal in a web page (xterm.js: cockpit, web SSH) with no `terminal` role and no local pty | none | **not covered**; documented; a site plugin on such a page is the user's explicit choice |
| FN-8 | Plaintext echo of a secret without a recognised prompt | none | leaks in every design (§1) |
| FN-9 | Shared tmux session shown in two terminal apps, the unfocused one has a T3 plugin | ME/NE pause only the focused one | mask run visible to the unfocused one except R-2 |
| FP-1 | `stty -echo` scripts, `expect`, canonical no-echo tools | TE | pause while it lasts |
| FP-2 | TUI key the application ignores (vim `j` at the last line) | NE | ≥ 3 s pause of T3 only |
| FP-3 | Echo delayed > 150 ms on a loaded host or a slow link | NE | brief pause; Remote mode adapts |
| FP-4 | Unanswered `sudo` in a background tab of the same app | CP | that app's T3 paused until answered; `explain` names the pty and program |
| FP-5 | Output that looks like a prompt at the caret | PT | until the next newline |

Usability cost: only T3 plugins in terminal-class scopes pause; the core, first-party extensions (ext-vte) and
speech are untouched. Expected frequency: a few pauses of 3-5 s per hour of terminal work. `report.secure_input`
(cue on Entry and resume, default off, quick toggle) follows the per-field verbosity rule.

**Side channels that remain:**

- **S-1 Pause metadata:** existence and duration at 1 s resolution, 3 s floor (≈ 5 characters at typing speed).
  Rounding to a coarser grid trades plugin freshness for less length information; 1 s is the proposal.
- **S-2 First key before classification:** none is released before G-1(b) classifies it; FN-2's equal-mask case
  is the exception.
- **S-3 Scrollback:** closed by R-1/R-2 for detected and pattern-matching prompts; open for FN-3/FN-7/FN-9.
- **S-4 Probe load:** probes are fixed-cadence in Entry, so the helper's and daemon's CPU use does not follow keys;
  other scopes' plugins see only `now-ms` at 1 ms over their own jobs.
- **S-5 Failure count:** "Sorry, try again" after resume reveals failed attempts, not the secret.
- **S-6 Typing biometrics of ordinary commands:** released with each echo (not a secret by this threat model; B
  removes it, A does not).

## 5. Cost and complexity

- **Code (estimate):** daemon pty sweep thread with deadlines ~250 lines; helper `CP` request replacing `FG` ~250;
  `sysscope` signals, `TermCred`, attribution ~600; gate and redaction in the plugin host ~450; correlator hooks for
  NE/ME ~150; tests (private-pty fixtures for each program in §2.1, property test of G-1..G-5 over random event logs,
  e2e with ext-vte) ~1000. Slice 12h grows from "helper `FG` + machine" to about two slices (12h-a sweep, CP and
  machine; 12h-b gate, redaction, NE/ME/PT).
- **Runtime:** nil without an active T3 terminal plugin. With one: a sweep per key and per gated batch (N user ptys
  × a few µs in Rust, off the keypress path, background class), a `/proc` scan ≈ 2-5 ms at 1 Hz on the helper,
  release delay ≈ echo latency + one sweep. Core keypress → speech p99 is unaffected (no new work on the writer
  turn).
- **Data:** `scopes.toml` `[terminal]` gains `gate-programs`, `auth-programs`, `remote-programs`, `mask-chars`,
  `prompt-patterns` (per locale); `credential-programs` is split; `gpg` is dropped (gpg 2 reads passphrases through
  pinentry, and `git log --show-signature` would flicker pauses); loopback pinentry is TE.

**Where B fails (as I read it):** in a terminal, typed input and program output are one buffer and AT-SPI cannot
separate them; masked echo and redrawn fields are output. B must therefore either withhold all terminal text from
T3 (terminal plugins become useless: no TUI labelling, no output-driven facts) or deliver text and still leak mask
runs and scrollback, which needs A's detector; "no per-key timing" needs every caret and text change quantised for
every terminal, all the time. B is stronger only on FN-3/FN-7, and A offers `remote_t3 = paused` for exactly that.

## 6. What changes in ADR-0031

1. §2.11.5 is replaced by §2 of this document: signals TE, CP, NE (no effect), ME, PT, MAN, UNK; the gate G-1..G-5;
   `TermCred` with `Draining`; attribution rules; Remote mode.
2. §2.11.4 `[terminal]`: split lists as in §5, drop `gpg`, add `remote-programs`, `mask-chars`, `prompt-patterns`.
3. QL-13 answered: per application, all tabs; unattributed ptys pause the focused terminal application only.
   QL-14 answered: `ssh` not a credential program; Remote mode; option `terminal.remote_t3`.
4. Invariants: I-L10 extended to "no T3 code runs for a terminal-class scope from Entry until resume, and no datum
   is released without a sweep that started after it"; new **I-L11** (G-3 resume grid) and **I-L12** (G-4
   redaction of every T3 text read in a terminal-class scope).
5. ADR-0026 §2.4.8 P-1 gains "never in Entry or Draining"; AP-4 stays.
6. Verification items: **V-4** owner and mode of `sudo use_pty` inner ptys; **V-5** where flatpak terminals and
   toolbox allocate ptys; **V-6** termios at the prompt for OpenSSH, sudo with and without `pwfeedback`, MariaDB,
   x/term, rpassword, pinentry loopback, on private ptys.
7. Metrics: zero released data in Entry over a property test of 10^6 random event logs; per-program detection
   matrix (V-6 programs + nmtui, whiptail, a Node prompt, remote sudo over a local sshd in a private session): each
   row detected before the first released datum; FP rate on a 1 h scripted terminal soak (vim, less, htop, git,
   builds) ≤ 6 pauses; release delay p99 ≤ echo latency + 2 ms.
