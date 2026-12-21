# Accessibility sources: AT-SPI and AccessKit side by side

gorca reads applications through AT-SPI2 by default, and that stays on. From 0.5 an optional
second accessibility source, the AccessKit-tree connector, can run beside AT-SPI. It is a
developer and test feature in 0.5: there is no upstream `accesskit` crate dependency, no live
Newton (Wayland/D-Bus) transport, and no speech announcement or `report.*` key. The design
record is [ADR-0014](../adr/0014-second-connector-accesskit.md); the settings are in the
[configuration reference](../config-reference.md#accessibility-sources).

## What the AccessKit source is

The source is three crates:

- `gorca-sem-accesskit` — the pure, transport-neutral contract v1 (tree update shapes,
  validation, tree state and diff, text-run flattening, role/state/property tables and the
  `accesskit` source-profile bundle);
- `gorca-connector-accesskit` — the concrete connector: an in-process test channel and a
  same-uid AF_UNIX socket, one session task per connection, local query answering and action
  frames;
- `gorca-identity` — the shared verified process identity (`/proc` checks, executable evidence
  and the identity helper), also used by the AT-SPI connector.

The core never imports these crates, `accesskit*` or any connector type; `cargo xtask deps`
rules 1, 2, 3, 10 and 14 and a reachability test prove that `gorca-core` has no path to them.

AccessKit is a **Primary** source in the ADR-0024 sense. It emits `SrcRecord`s through one
normaliser and owns its node existence through its `NodeKey`s; the application actor's `FUSE`
computes effective semantics. It is not a `FactSource`, does not use `FactPort`, and never
writes effective semantics itself. The source profile has no AT-SPI quirk rows and its primary
slot list is `["p0"]`.

## Configuration

`[sources]` is read once at startup, so changing it needs a restart. AT-SPI has no off switch in
0.5 and stays the baseline reader.

| Key | Default | Meaning |
|---|---|---|
| `sources.accesskit` | `false` | Enable the AccessKit-tree connector and its local socket. Off means no socket, task, thread or cost. |
| `sources.accesskit_socket` | `""` | Absolute socket path of at most 107 bytes; empty uses `$XDG_RUNTIME_DIR/gorca/accesskit.sock`. |
| `sources.prefer` | `"atspi"` | Owner when both connectors report the same verified application: `atspi` or `accesskit`. |

The socket path is validated by `gorca config check`: an empty string or an absolute path of at
most 107 bytes with no NUL byte and a parent directory; an invalid value is diagnosed and the
default path is kept. On startup the daemon resolves the default from its runtime directory and
passes the path to the connector; the connector never reads the environment itself.

The connector creates a missing parent directory with mode 0700, binds the socket with mode 0600
and removes it on a clean shutdown. An existing path that is not a socket, or a socket owned by
another user, is refused: the connector logs the failure and retries with backoff, and keeps
retrying until the path is fixed or gorca is restarted. A stale socket of your own user is
replaced after its type is checked. Only peers with the daemon's uid are accepted: a peer with
another uid is closed before any frame is read.

If `accesskit = true` but the socket path is empty and there is no runtime directory, gorca logs
a warning and leaves the connector off. In safe mode (`--safe-mode` or the safe-mode marker)
the connector does not start whatever `[sources]` says, and gorca logs one info line.

## Side-by-side ownership and deduplication

One producer connection is one application scope; each tree in it is a window or surface of that
application. A connector-owned synthetic application root (`Role::Application`) is the
application's `AppInfo.root`.

The process identity is `(pid, start time)`, verified from `SO_PEERCRED` on the socket plus
`/proc` and the shared identity helper. Two announcements with the same verified identity are
the same application, whichever connector made them:

- `sources.prefer` picks the owner, regardless of which connector announces first.
- The other connector's announcement is refused as a duplicate (`Deduplicated`) and retried with
  backoff, not treated as a permanent failure.
- If the preferred connector announces later, it preempts the current owner: the old
  application actor is retired, the Reader gets the app-gone event, and the new actor starts.
  The final owner is always the preferred connector.
- When the owner exits, a waiting connector's retry can take over. There is no stale owner
  entry.
- An application whose identity cannot be verified can be owned only by the preferred source.
  With the default `prefer = "atspi"` an unidentified AccessKit application is refused; with
  `prefer = "accesskit"` unidentified AT-SPI applications are refused while AccessKit is
  enabled. `prefer = "accesskit"` is only used while `accesskit = true`; with the connector off,
  AT-SPI owns everything.

Exactly one connector owns an application, so every node has one `AppId` and one application
actor and cannot be spoken twice. The two trees are not merged node by node in 0.5:
`PrimarySlot::P1` stays reserved and per-role or per-app source selection is future work. The
restriction applies to applications, not to the reader: AT-SPI-only and AccessKit-only
applications coexist normally.

Extension manifests can match the owning connector with `connector = ["accesskit"]` (or
`"atspi"`), like the existing `app_name` and `toolkit` matchers.

## Socket transport and protocol v1 (GAK1)

The transport is an AF_UNIX `SOCK_STREAM` listener; a producer connects and sends frames. One
connection is one application. Each frame is a 12-byte little-endian header followed by a JSON
payload:

```
frame := "GAK1" | version u16 LE (=1) | kind u8 | flags u8 (=0) | len u32 LE | payload[len]
```

Frame kinds: `1` Hello, `2` Update, `10` Action (connector to producer), `11` Close. Payloads
are strict JSON: unknown fields, wrong contract version or unknown kind/flags are protocol
errors, not silently ignored. Header and length are checked before any allocation. Limits are
64 MiB per frame, 64 KiB for Hello, 200 000 nodes in one update, 500 000 live nodes in one tree
and depth 512.

### Handshake

After connecting, the producer sends a Hello frame within 2 seconds:

```json
{"protocol": 1, "app_name": "Demo", "toolkit": "gtk4", "producer": "my-test"}
```

`app_name`, `toolkit` and `producer` are optional. No Update is applied before Hello (up to 64
Updates arriving early are buffered). Claims are untrusted hints: they are used for display,
the source profile, extension matching, privacy matching and the web-engine guard, and never
grant a capability. The producer may send Hello and Update in either order; a missing or invalid
Hello closes the session. A second Hello is a protocol error.

### Update frames

One frame carries one contract `TreeUpdate`:

```json
{
  "tree": {"id": 1, "root": 1, "app_name": "Demo", "toolkit": "gtk4", "scale": 1.0, "full": true},
  "nodes": [
    {"id": 1, "role": "window", "label": "Form", "children": [2]},
    {"id": 2, "role": "button", "label": "Submit",
     "states": ["FOCUSABLE", "FOCUSED"], "actions": ["click", "focus"], "children": []}
  ],
  "focus": 2,
  "removed": []
}
```

- `tree` is required on the first update of a tree and may repeat metadata later. `id` is
  producer-local and unique while the tree lives (0 is reserved for the synthetic application
  root); `root` must exist; `full = true` marks a complete tree and removes nodes no longer
  reachable; `scale` is physical pixels per logical pixel (default 1.0). `window` carries
  `title`, `origin: [x, y]`, `size: [w, h]` and `active` in global logical coordinates.
- `nodes` carries a **complete current record** for every added or changed node. A field absent
  from a new record clears the old value; partial records are a protocol error.
- Each node record has:
  - `id` and `role` (a contract role name such as `window`, `button`, `check_box`,
    `text_input`, `password_input`);
  - `states`, either a bit mask or a list of names: `FOCUSED`, `FOCUSABLE`, `DISABLED`,
    `HIDDEN`, `SELECTED`, `TOGGLED`, `EXPANDED`, `COLLAPSED`, `READ_ONLY`, `REQUIRED`,
    `INVALID`, `BUSY`, `MODAL`, `MULTILINE`, `HAS_POPUP`, `ACTIVE`, `VISITED`, `OFFSCREEN`,
    `MIXED`, `SELECTABLE`, `TRANSIENT`, `MANAGES_DESCENDANTS`;
  - optional `label`, `description`, `bounds` (`x`, `y`, `w`, `h`: physical pixels relative to
    the tree root), `children` (ordered ids, one parent per node), `actions`, `text`, `props`
    and `accessible_id`;
  - `value`: `{"text": "..."}` or a range `{"current", "min", "max", "step"?}`;
  - `actions`: canonical verbs `click`, `focus`, `blur`, `expand`, `collapse`, `increment`,
    `decrement`, `scroll_into_view`, `set_value`, `set_text_selection`, `show_context_menu`,
    `select`. A `custom:<name>` verb is kept for diagnostics only and never executed;
  - `text`: flattened container text `{"value", "word_starts"?, "caret"?, "selections"?,
    "lines"?}`. All offsets are Unicode scalar offsets; a selection is `{"start", "end"}` or
    `[start, end]`; a line is `{"range", "text", "bounds"?}`;
  - `props`: `orientation`, `level`, `pos_in_set`, `set_size`, `row`, `column`, `row_span`,
    `column_span`, `sort`, `live` (`politeness`, `atomic`, `relevant`, `root`), `current`,
    `invalid`, `has_popup`, `toggled` (`off`/`on`/`mixed`), `expanded`
    (`collapsed`/`expanded`), `keyshortcuts`, `placeholder`, `role_description`, `value_text`,
    `name_from`, `multiselectable`, `secret`;
  - `accessible_id`: an author-provided DOM/HTML id, only when the producer has one. It maps to
    `dom_id`; it is never fabricated from node ids.
- Text runs are never nodes. Flatten descendant runs into the nearest text container in
  document order (inline objects become U+FFFC) and put caret and selections on that container
  as scalar offsets. The container's key is stable across edits; a caret past the end is
  clamped, and a changing run id never causes a focus change or cursor jump.
- `focus` is this tree's focused node; omitted means the tree has none. When the focused tree
  closes or reports no focus, no artificial focus is sent.
- `removed` lists optional early tombstones; nodes unreachable from `root` are removed anyway.
  A removed `(tree, node)` pair gets no new `LocalId` if it reappears later, and keys are never
  reused.

String caps at admission: `label`, `description` and value text 1 KiB, `role_description` 64
bytes, `accessible_id` 256 bytes, role and action names 64 bytes; longer strings are truncated
at a character boundary and counted.

Validation is total and never panics. Cycles, duplicate ids, unknown children, a missing root or
focus, invalid geometry and out-of-range offsets are handled as follows: a rejected frame is
dropped and counted; the tree needs a resync, which the next valid full update provides; three
consecutive invalid frames close the session and retire the application. One bad producer never
affects another session or the core. A session runs in its own task with panic containment.

### Action frames

The connector sends actions to the producer as `{"tree": ..., "node": ..., "action": "...",
"text"?: "...", "range"?: [start, end]}`. Actions are fire-and-forget in v1: there is no reply
frame. The core request is answered as soon as the frame is written to the connection (or
`NotSupported` when the node does not list that action); the effect is confirmed only by the
next update the producer sends. If the connection is gone the answer is `Gone`.

Mapping from core actions: default/click → `click`, focus → `focus`, set caret → `set_text_selection`
with a collapsed range, select → `select` (or `set_text_selection` when the node has text),
scroll into view → `scroll_into_view`, context menu → `show_context_menu`, set value →
`set_value` with the text or the number as text.

### Close and reconnect

A `Close` frame with an optional `reason` closes the session, as does EOF. The application is
retired, its nodes are tombstoned and the scope is removed. A reconnect is a new application
scope with a new `AppId`; serials are never reused.

### Local answering

Queries are answered from the session's last committed tree state, with no producer round trip:
subtree snapshots and `CacheDump` (all live nodes in bounded batches, `truncated` at the
cap), collection queries, `Probe`, text queries, actions, `HitTest` and `Locate` are local. A
producer that stops sending keeps its last tree; requests time out or answer from that tree,
never blocking the core. Frames are applied in bounded batches with coalesced snapshots and
events, so a producer flooding updates does not flood the core; focus events are never dropped.

- `HitTest` returns the deepest showing node whose bounds contain the point.
- `Locate` without `strict` returns a window point built from the node bounds clipped by its
  ancestors and the window rect, choosing the point by `LocateAim`; it needs `bounds` and window
  geometry. `Locate` with `strict = true` is refused (`LOCATE_COVERED`), because contract v1 has
  no verified application hit test.
- `GetText`, `CaretOffset`, `Window`, `AtOffset` for character, word, line and paragraph,
  `Selections` and `Screen` are answered from the container's `TextData`; replies are capped at
  64 KiB and offsets are scalar. `Attributes` and `Format` are `NotSupported`; sentence
  `AtOffset` is `NotSupported`. `VisibleLines` needs line geometry in `lines`.

### Mapping notes

Every contract role is mapped or listed on an explicit unmapped list; an unknown role becomes
`Role::Unknown` with the raw role kept as an attribute and is counted. `Toggled` is
role-dependent: `check_box`, `switch`, `radio_button` and checkable menu items get the check
group and `Mixed` sets the mixed state; buttons and toggle buttons get the press group.
`password_input` maps to `PasswordEntry` / `PasswordBox`. Bounds are converted from physical
tree-local pixels to window-local logical pixels with `scale`; non-finite, negative-size or
absurd bounds are treated as absent, never clamped into a fake rectangle.

## Test fixtures, producer and harness

`crates/gorca-testkit/src/accesskit.rs` provides the sanitized contract-v1 fixtures and the
producer side of the socket transport:

- `form_update`, `form_focus_update`, `form_label_update` — the same ten-node form as the
  AT-SPI fake application (`tests/harness/fakeapp.py --scenario form`);
- `password_update`, `sensitive_update`, `web_update` — privacy fixtures whose text carries
  clearly synthetic canary tokens (`CANARY_PASSWORD`, `CANARY_PASSWORD_LABEL`,
  `CANARY_SENSITIVE_LABEL`, `CANARY_WEB_APP`); none is a real secret;
- `encode_hello`, `encode_update`, `encode_close`, `encode_frame`, `decode_frame` and
  `MalformedFrames` (bad magic, bad version, unknown kind, bad flags, oversize, truncated,
  unsupported protocol, unknown update field);
- `SocketProducer` — an async client with `connect`, `connect_retry`, `send_raw`,
  `send_hello`, `send_update`, `send_close`, `recv_frame` and `closed_within`.

In-process tests use the connector's `ChannelSource` (with `ChannelProducer`/`ChannelIngress`)
and decode the same fixture JSON through the connector's public `protocol::decode_update`; the
testkit's dependency on it is test-only, so the production dependency graph still obeys rules 3
and 14.

The acceptance tests run without a bus or a live session:

```sh
. ./env.sh
cargo test -p gorca-sem-accesskit
cargo test -p gorca-connector-accesskit
cargo test -p gorca-testkit --test accesskit_acceptance
cargo xtask deps
```

The private-session acceptance tests run inside a private display-less session with its own
buses and temporary runtime directories:

```sh
tests/harness/accesskit/run_n2.sh
```

That script wraps `tools/private-session.sh --no-display --quiet -- cargo test -p
gorca-testkit --test accesskit_n2 -- --nocapture --test-threads=1`. `tests/harness/accesskit/dual_app.py`
is one process that exposes the same synthetic form through AT-SPI and the AccessKit socket
(`--socket PATH`, `--mode dual|atspi-only|accesskit-only`, `--order atspi|accesskit`,
`--scenario form|password|sensitive|web`, `--name`, `--toolkit`, canary labels). The N2 tests
cover both preferences and both arrival orders (default owner AT-SPI, one application actor,
20 focus moves each spoken once), an AccessKit-only application, a disabled connector creating
no socket and leaving the AT-SPI baseline unchanged, the privacy canary sweep and web refusal,
and reconnect, disconnect and malformed frames in the daemon. The tests refuse to run outside
the private session (`GORCA_PRIVATE_SESSION=1`) and never touch the live session.

## Diagnostics and explain

`explain` reports the owning source of the spoken utterance: `sources=[accesskit]` for an
AccessKit-owned application and `sources=[atspi]` for AT-SPI (also when no application context
is known). When the connector is enabled, the directory registers the primary source
`accesskit` (slot 1, generation 0) beside `atspi` (slot 0); when it is disabled, no AccessKit
source entry exists.

Counters are redacted (no text, labels, values or ids) and appear in the daemon's
`counters.toml` under `~/.local/state/gorca/` and in the `gorca diag` bundle:

- per-session: `accesskit_connections`, `accesskit_active_sessions`,
  `accesskit_updates_applied`, `accesskit_updates_invalid`,
  `accesskit_updates_dropped_stale`, `accesskit_nodes_live`, `accesskit_actions_sent`,
  `accesskit_stale_reads`, `accesskit_session_panics`, `accesskit_protocol_errors`,
  `accesskit_bytes_in`, `accesskit_snapshot_retries`, `accesskit_announce_retries`;
- core arbitration: `sources_announced`, `sources_announced_atspi`,
  `sources_announced_accesskit`, `sources_deduped`, `sources_deduped_atspi`,
  `sources_deduped_accesskit`, `sources_preempted`, `sources_unverified_refused`,
  `sources_web_refused`, `sources_retries`.

A deduplicated application shows the retry count; a refused unverified or web application is
counted in its own counter. No speech notice is generated for either.

## Privacy and secrets

- **Passwords:** `password_input` maps to the password role and the shared secret path; the
  password text is carried in snapshots and text data for the core's echo and secret rules, and
  the connector never logs labels, values, text, descriptions or accessible ids.
- **Sensitive applications:** the `[security] sensitive_apps` denylist is evaluated on the
  untrusted application name and toolkit claims plus the verified executable identity, and the
  whole application is sticky-secret for its lifetime.
- **Modal dialogs:** `MODAL` state and dialog roles feed the same modal-subtree secret rule as
  AT-SPI; a dialog without the state is not invented, and the password node itself is still
  secret.
- **Browsers:** the AccessKit source declares no private-window detection in 0.5. The core fails
  closed: an application whose toolkit claim names a web engine (`gecko`, `blink`, `chromium` or
  `electron`) is refused and counted, never owned by AccessKit. Browsers remain on AT-SPI, where
  private-window detection exists.
- **Transport:** only a same-uid AF_UNIX socket (or the in-process test channel). No network, no
  D-Bus, no key events, no grabs, no screen capture, no environment reads in the connector. The
  directory is 0700 and the socket 0600.
- **Same-user caveat:** a same-uid process can connect and present an arbitrary tree, just as it
  could over AT-SPI. AccessKit ownership grants it nothing new: it cannot mint another
  application's `AppId`, cannot own a matched AT-SPI application under the default preference,
  and cannot bypass the password, sensitive-application, modal or browser rules above.

## Limitations in 0.5

- No upstream `accesskit` crate dependency: contract v1 is gorca's own versioned format, with a
  documented adapter seam for adding an upstream AccessKit version later (enum drift, strict
  field casing, validation and no panics on invalid updates).
- No live Newton transport: the June 2024 prototype's Wayland staging protocol, Mutter's D-Bus
  accessibility manager and its broadcast key events are out of scope. A Newton transport would
  reuse the same normaliser and contract through the adapter seam.
- Browser applications are refused on this source until a native private-window signal exists.
- One owner per application, no node-level fusion of two primaries; `P1` is reserved. There is
  no per-role source switching and no per-application override of `prefer`.
- `prefer = "accesskit"` suppresses unidentified AT-SPI applications while AccessKit is enabled
  (their identity cannot be verified, so they are not eligible under the non-preferred rule).
- `Locate` with `strict = true` is refused; `Attributes`, `Format` and sentence `AtOffset` are
  not supported; `VisibleLines` needs line geometry from the producer.
- No idle timeout: a connection that stops sending keeps its last tree until it closes.
- AccessKit applications report `dump_complete = false`, conservatively, because a producer may
  omit hidden or offscreen nodes.
- No speech announcement, no `report.*` key, no per-application source setting or source
  selection UI; diagnostics are counters, logs and `explain` labels only.

## Where the code lives

| Area | Path |
|---|---|
| Contract v1, validation, mapping, profile | `crates/gorca-sem-accesskit/src/` |
| Connector, framing, transport, sessions, queries | `crates/gorca-connector-accesskit/src/` |
| Shared verified identity and identity helper | `crates/gorca-identity/src/` |
| Cross-connector arbitration | `crates/gorca-connector-api/src/registry.rs` |
| Explain source labels and source directory | `crates/gorca-core/src/commands/diag.rs`, `crates/gorca-core/src/directory.rs` |
| Core counters | `crates/gorca-core/src/runtime.rs`, `crates/gorca-daemon/src/counters.rs` |
| Schema 9 `[sources]` | `crates/gorca-config/src/settings.rs`, `crates/gorca-config/src/load.rs` |
| Daemon startup, safe mode and supervision | `crates/gorca-daemon/src/lib.rs`, `crates/gorca-daemon/src/wire.rs`, `crates/gorca-daemon/src/wire_sources.rs` |
| Testkit fixtures and producer | `crates/gorca-testkit/src/accesskit.rs` |
| Acceptance and N2 tests | `crates/gorca-testkit/tests/accesskit_acceptance.rs`, `crates/gorca-testkit/tests/accesskit_n2.rs`, `tests/harness/accesskit/` |
