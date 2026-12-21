# Braille output

gorca 0.4.0 shows what it speaks and lets you read and navigate by touch: focus, windows,
caret lines, review and browse lines, the chooser, prompts, where-am-I and notices are all
rendered on a braille display through BrlAPI, translated client-side with liblouis. Routing
keys move the caret or the review/browse cursor; display keys pan and navigate. Braille comes
from the same presentation as speech, never blocks or changes speech, and follows the same
secret rules (ADR-0009).

The complete list of settings is in the [`[braille]` reference](../config-reference.md#braille).
The acceptance checklist for testers on a real display is
[`docs/plan/checklists/braille.md`](../plan/checklists/braille.md).

## Requirements and the helper sidecar

Braille is optional. It needs:

- a running BrlAPI server with a display attached (usually `brltty` from Debian, with your
  display's driver);
- the system libraries `libbrlapi0.8` and `liblouis20` with the liblouis tables
  (`liblouis-data`) — on Debian 13: `sudo apt-get install --no-install-recommends libbrlapi0.8
  liblouis20 liblouis-data` (brltty is usually installed with the display);
- the `gorca-braille-helper` executable.

The portable `gorca` binary is static musl and cannot load the glibc BrlAPI/liblouis
libraries, so translation, BrlAPI and liblouis run in a small helper process that gorca
starts on demand when `braille.enabled = true` and stops when it is off. A helper crash or
stall is isolated: gorca restarts it and speech is unaffected. If the helper or either
library is missing, braille is unavailable and everything else runs unchanged.

gorca looks for the helper in this order:

1. the path in the `GORCA_BRAILLE_HELPER` environment variable;
2. `gorca-braille-helper` next to the `gorca` executable;
3. `<prefix>/libexec/gorca/gorca-braille-helper` (for an installed `/usr/local/bin/gorca` that
   is `/usr/local/libexec/gorca/gorca-braille-helper`).

From a source checkout, build the helper for your glibc host and install it under that path:

```sh
. ./env.sh
cargo build --release -p gorca-braille-brlapi --bin gorca-braille-helper
sudo install -Dm755 target/release/gorca-braille-helper /usr/local/libexec/gorca/gorca-braille-helper
```

If gorca runs as the systemd user service, `GORCA_BRAILLE_HELPER` must be set for the service
(for example in a `systemctl --user edit gorca.service` drop-in), not only in your shell.

BrlAPI uses its default authorization (`/etc/brlapi.key` with polkit), which normally works
for a logged-in desktop user. If your brltty was started with another key or host, set
`BRLAPI_AUTH` or `BRLAPI_HOST` in the same environment as the service; gorca adds no host or
auth settings of its own.

## Enable braille

`[braille] enabled` is `true` by default. When a display is ready, focus, window and caret-line
presentations appear; when none is connected, braille stays silent and idle. Turn it off or on
live without a restart:

```sh
gorca ctl set braille.enabled true
gorca ctl set braille.enabled false
```

Every `[braille]` key and `report.braille` applies live. A typical configuration:

```toml
[braille]
enabled = true
display_size = 0          # 0 = hardware width
table = "auto"
computer_braille = "auto"
dots = "auto"
cursor = "dots78"
status_cells = "off"
routing_keys = true
focus = true
change = true
extended_keys = false
verbosity = "brief"
flash = true

[report]
braille = true
```

| Setting | What it does |
|---|---|
| `enabled` | Master switch; off stops the helper and clears the display. |
| `display_size` | Logical columns (`0` = hardware width; clamped to the hardware, remaining cells blank). |
| `table` | `"auto"` or literary table overrides (see [Tables](#tables)). |
| `computer_braille` | `"auto"` uses computer braille in terminals, editable text/caret lines and code-like fields; `"always"` or `"never"` force it. |
| `dots` | `"auto"` from the device (6 or 8), or force `"6"`/`"8"`. |
| `cursor` | `dots78`, `dot7`, `dot8`, `blink` (BrlAPI server cursor) or `off`; dot styles fall back to `blink` on a 6-dot display. |
| `status_cells` | `off`, `left` (mode letter), `right` (priority flag) or `both`. |
| `routing_keys` | Accept routing keys; false leaves them to brltty. |
| `focus`, `change` | Show focus/window/caret-line and change presentations. |
| `extended_keys` | Accept function and extended display keys so they can be bound; false leaves them to brltty. |
| `verbosity` | `brief` (catalog abbreviations for role and state words) or `full` (the same words as speech). |
| `flash` | Show notices and confirmations for 2 seconds, then restore the previous frame. |
| `report.braille` | Speak display lost/restored (after a 2 s grace), unavailable and table fallback once. |

Use `gorca ctl set` or the settings app to change them; `gorca config check` validates the file
syntax without starting gorca.

## Display keys and the `brl+` keymap

Display keys are bound in the ordinary keymap with `brl+<canonical key name>` chords. They never
become keyboard grabs. The canonical names are `pan_left`, `pan_right`, `pan_left_half`,
`pan_right_half`, `cell_left`, `cell_right`, `line_up`, `line_down`, `top`, `bottom`,
`line_start`, `line_end`, `win_up`, `win_down`, `home`, `back`, `refresh`, `fn1`..`fn12`,
`pref_menu`, `info` and `help`. A `brl+` chord takes no other modifier and no press count; an
unknown or malformed chord is a configuration diagnostic and is ignored. Unbound keys are
swallowed (input help reports them as an unbound braille key). Routing keys are handled as
positional events and are not chords.

What brltty sends for a physical key depends on the display; the shipped `braille.toml` preset
covers the generic BrlAPI commands:

| Context | Shipped `brl+` bindings |
|---|---|
| `global` | `pan_left`/`pan_right`, `pan_left_half`/`pan_right_half`, `cell_left`/`cell_right` pan the display; `refresh` refreshes and reconnects; `line_up`/`line_down` = review above/below; `win_up`/`win_down` = review page up/down; `top`/`bottom` = review top/bottom; `line_start`/`line_end` = review line start/end |
| `browse` | `line_up`/`line_down`, `win_up`/`win_down`, `top`/`bottom`, `line_start`/`line_end` move the browse cursor by line, page, top/bottom and line start/end |
| `chooser` | `line_up`/`line_down`, `win_up`/`win_down`, `top`/`bottom` = chooser prev/next, page up/down, first/last |
| `prompt` | `cell_left`/`cell_right` = cursor left/right; `line_start`/`line_end` = home/end; `line_up`/`line_down` = history prev/next |

The seven core commands behind this are `braille.pan_left`, `braille.pan_right`,
`braille.pan_left_half`, `braille.pan_right_half`, `braille.pan_left_cell`,
`braille.pan_right_cell` and `braille.refresh`. Display keys execute ordinary commands, so they
speak normally (pan and refresh are silent). You can also bind the pan or refresh commands to a
keyboard chord, for example:

```sh
gorca ctl commands bind global "gorca+alt+b" braille.refresh
gorca ctl commands list          # shows the active brl+ bindings too
```

`fn1`..`fn12`, `pref_menu`, `info` and `help` are only forwarded to gorca when
`braille.extended_keys = true`; otherwise brltty keeps its own functions for them. Bind them in
your `gorca.toml` once enabled, for example:

```toml
[keymap.global]
"brl+fn1" = "info.where_am_i"
```

### Per-display-driver bindings

A display may need a different binding for one key. Add a driver table keyed by the lower-case
BrlAPI driver code (for example `vr` for the virtual display, `bm`, `fs`, and similar codes for
real displays). Driver tables accept only `brl+` chords; anything else is diagnosed and ignored.

```toml
[keymap."brl:fs".global]
"brl+top" = "none"              # unbind review.top for this display
[keymap."brl:fs".browse]
"brl+line_down" = "browse.cursor_next_line"
```

Lookup for a braille chord in the current mode with an active driver checks, in order: that
driver's context, that driver's `global`, your general context, your general `global`, the
preset context, the preset `global`. `"none"` unbinds the chord and ends the lookup for it
(no fall-through to the rest of the group or the general layers). No driver rows ship by default because
brltty already maps hardware keys to generic commands; add rows only for quirks. The driver
code and model are recorded when a new display is tested (see the checklist).

### Routing keys

With `routing_keys = true` (default), pressing a routing key on a cell moves the cursor there:
in focus mode it moves the text caret in an editable field (optimistically re-brailling
immediately, before the application confirms), in review mode it moves the review cursor to
that cell's character or zone, and in browse mode it moves the browse cursor without
activating a link. Routing on a status cell, withheld content, stale frame or padding does
nothing. Routing in chooser and prompt is not implemented in 0.4.0 and is ignored.

## Tables

The built-in table registry is:

| Language | Literary (default) | Computer | Contracted literary (opt-in) |
|---|---|---|---|
| Russian (`ru`) | `ru-litbrl.ctb` | `ru.ctb` | `ru-ru-g1.ctb` |
| English (`en`) | `en-us-g1.ctb` | `en-us-comp8.ctb` | `en-us-g2.ctb`; `en-ueb-g1.ctb`, `en-ueb-g2.ctb` and `en-GB-g2.ctb` are also available through an override |

Other languages fall back to the UI language's table, then English. `braille.table` selects
literary tables only; computer braille is selected automatically by `braille.computer_braille`.
Names must be ASCII letters, digits, `.`, `_` or `-` (no path separators), at most 64 bytes,
with at most 32 entries in one setting.

```toml
[braille]
# Russian literary by default, contracted Grade 2 English for English content:
table = "ru=ru-litbrl.ctb,en=en-us-g2.ctb"
```

A bare table (`table = "en-us-g2.ctb"`) applies to the UI language. Contracted tables are
opt-in; auto mode keeps computer braille in terminals and editable fields so typed text, code
and identifiers are unambiguous. Capitals come from the table itself (for example dot 7 for
Cyrillic capitals in `ru.ctb`, dot 8 for Latin), never from gorca. On a 6-dot display a
computer-braille request falls back to the language's 6-dot literary table. If a table name is
unknown or cannot be loaded, gorca keeps the previous working table (or the registry default)
and announces the fallback once when `report.braille = true`.

## Verbosity, status cells and notices

`braille.verbosity = "brief"` (default) abbreviates role and state words using the catalog
(for example `btn`, `chk`, `exp`, `h`; Russian `кнп`, `отм`, `з`). Names, values, descriptions
and text are never abbreviated. With `verbosity = "full"` the braille words are exactly the
speech words.

`braille.status_cells` reserves columns of the text area because BrlAPI has no status area.
The left glyph is the mode's BRF letter: `f` focus, `b` browse, `r` review, `c` chooser,
`p` prompt, `t` pass-through, `h` input help. The right glyph is the highest applicable flag:
`x` withheld (secret), `m` flash, `s` selection, `>` more content to the right, `<` more content
to the left. Status cells are suppressed on very narrow displays (when fewer than 8 content
columns would remain) and never route.

Notices, confirmations and incoming notifications flash for 2 seconds and then restore the
previous frame; a newer presentation replaces a flash. Display loss/restore, unavailable and
table fallback are spoken notices (they do not replace the braille frame): if a display is lost
and comes back within 2 seconds nothing is spoken; a longer loss is announced once, and its
restore when the display returns, when `report.braille = true`.

## Secret behavior

Secret content always fails closed on braille, with no setting to reveal it:

- a password field shows the localized hidden marker (`hidden` / `скрыто`) with no cursor
  mapping, route or length information; its field name and role stay if the surrounding entry
  is not secret;
- a whole-secret presentation — an application in `[security] sensitive_apps`, a modal
  password prompt, a private/incognito browser window, a secret document or review line, a
  secret terminal line — shows only the hidden marker, with no title, name, value, route or
  cursor;
- secret text never reaches the helper, its translation cache, logs, diagnostics or speech
  history; routing on withheld content does nothing.

## Troubleshooting

- **No braille and no message:** check that `braille.enabled` is `true`, that a display is
  connected and brltty is running, and that `libbrlapi0.8`/`liblouis20` are installed. With no
  display connected braille is silent by design.
- **Braille unavailable:** the helper or a library is missing or its ABI is unsupported.
  Check the helper location and permissions with the search order above; set
  `GORCA_BRAILLE_HELPER` if it is somewhere else. The daemon logs the spawn error and
  `braille helper reported unavailable` with the reason; read them with
  `journalctl --user -u gorca.service -n 50` (or wherever your gorca log goes). After fixing
  the path, `braille.refresh` (bound to `brl+refresh`) or toggling `braille.enabled` retries.
- **Braille stops after a reconnect or brltty restart:** gorca retries on its own (backoff up
  to 500 ms) and redraws the last presentation once the display is ready; the helper is
  restarted if it stalls. `braille.refresh` forces an immediate retry.
- **Wrong or missing cells:** check the UI/content language and `braille.table`; remember that
  contracted tables are opt-in. A bad table name produces the table fallback notice and keeps
  the previous table (`gorca config check` checks syntax only; liblouis checks the name at
  runtime).
- **Keys do nothing:** unbound `brl+` keys are swallowed; check your display key labels against
  the canonical names, try `braille.extended_keys = true` for function/`pref_menu`/`info`/`help`
  keys, and check `gorca ctl commands list`. Input help describes a bound chord's command or
  says the braille key is unbound.
- **A secret field shows the marker instead of text:** this is intended, including for
  sensitive applications, modal prompts, private browser windows and terminal password lines.

## Testing without a display

You do not need hardware to verify braille output. The repository has a private-session
harness that runs a virtual `brltty` (`vr` driver) and a virtual display peer in a private
user/mount/network namespace; it never touches the live `/var/lib/BrlAPI`, the system
`brltty.service` or a real display. Its scenarios cover connect/write, routing, display keys,
resize, unplug/replug, brltty restart, helper kill and malformed protocol input:

```sh
tests/harness/braille/run.sh                    # self-tests and all scenarios
tests/harness/braille/run.sh --only connect     # one scenario
tests/harness/braille/run.sh --build            # build the helper first
```

See [`tests/harness/braille/README.md`](../../tests/harness/braille/README.md) for prerequisites,
isolation rules and scenario details. Real-display acceptance still needs a physical display;
use [`docs/plan/checklists/braille.md`](../plan/checklists/braille.md) for that pass.
