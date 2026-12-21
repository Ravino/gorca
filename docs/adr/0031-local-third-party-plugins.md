# ADR-0031: Local, user-trusted third-party plugins for sites and applications (M18a-12)

Status: **Accepted** (r2, 2026-10-27: owner answers QL-1..QL-9 = the recommendations, QL-3 superseded by the
application-scope design §2.11; r1 Proposed 2026-10-27). Owner: architect. Changelog: §8.
Refines: ADR-0026 r8 §2.7 (tiers, system scopes, keys, output, permissions), §2.4.7.2 (labels L-1..L-4),
§2.4.8 (warm rules P-1..P-4, residency), §2.5 (budgets, fault model) and its r5 notes 11, 12 and 14; ADR-0019
§2.5 (lifecycle) and §2.8 (packaging) for local packages. Leaves ADR-0020 (store, signatures) untouched.
Builds on: ADR-0024 (fact sources, taint, `SourceState`), ADR-0027 (`.cwasm` cache), ADR-0028/0029/0030 (the 0.11
fact and action vocabulary: "trust affects facts, not input power", ADR-0028 §2.4).
Milestone: M18a-12 (third-party plugins), slices 12a..12h (§2.10). r2 also amends ADR-0026 §2.7 (identity
evidence, system scopes SS-1..SS-5, the `system-scopes` package) and §2.4.8.3 (O-3 in focus-mode scopes).

## 1. Context

The owner needs a site plugin for a private web application. That plugin must never be in the gorca repository
and must not be compiled into the daemon. The same mechanism must serve an unbounded number of plugins written by
hundreds of authors, the way NVDA add-ons do, with no special case for any one of them.

What exists today (verified on this branch):

- First-party packages live in `/usr/lib/gorca/addons/<dir>/` and are pinned by `plugins/pins.txt`
  (`<id> <sha256 of plugin.wasm>`), which `crates/gorca-daemon/src/plugins.rs:432` compiles in with
  `include_str!`. `tools/build-plugins.sh` regenerates the list; the daemon is rebuilt after it.
- The pin covers **`plugin.wasm` only**. The manifest (permissions, `[match] apps/urls`, `[[watch]]`) and the
  `i18n/*.msg` catalogs, which become spoken text, are not pinned (r5 note 2 of ADR-0026: "the installed directory
  is root's"). That is acceptable for a root-owned directory and wrong for a user-writable one.
- `$XDG_DATA_HOME/gorca/plugins` (`PluginOptions::user_dir`) is refused at load
  (`plugins.rs:706-718`: "third-party plugin packages are refused until system-scopes ships"); only tests can set
  `PluginOptions::allow_sideloaded`.
- `classify` (`crates/gorca-plugin-host/src/package.rs:325`) already knows `Source::Sideloaded` and
  `TrustTier::TrustedThirdParty`, but nothing can set `user_trusted = true`: there is no trust record.
- System-scope classification exists only for SS-3 (secret nodes: `RowsView::system_scope`,
  `plugins.rs:1084`). SS-1, SS-2 and SS-4 have no classifier; the first-party `system-scopes` package (P-0) is not
  built, and K0 data-only packages cannot load yet (`load_dir` requires `plugin.wasm`).
- Scope matching (`Entry::matches`, `plugins.rs:544`) checks world, `apps`, URL patterns (`urlmatch`, structural)
  and verified identity. The document URL is the **top-level** document's `DocURL`/`URI`
  (`crates/gorca-doc-source-atspi/src/source.rs:456`). Nested documents (iframes) are mirrored inline into the
  same document tree and carry no origin of their own, so a URL-scoped plugin would see a cross-origin iframe's
  content today.
- The URL arrives after the first block (r5.1 P-1): a URL-scoped scope opens late and replays the rows. Nothing
  binds a scope to a document generation, so a navigation from a matching origin to another one in the same tab
  is only safe because no third-party code runs yet.
- The daemon unit (`contrib/systemd/gorca.service`) runs with `ProtectSystem=strict` and no `ReadWritePaths=`: the
  whole home is read-only to the daemon. The `.cwasm` cache under `~/.cache` therefore misses on every start.
- The guest side has no SDK: `plugins/telegram-web` generates bindings from `../../wit/gorca-ext-0.10` and
  hard-codes registry numbers (`ROLE_HEADING = 28`, ...).
- The WASI shim traps every stdio, file, socket and environment import (`crates/gorca-plugin-host/src/wasi.rs`),
  so a guest cannot write its panic message anywhere.

### 1.1 Prior art and its failures

- **NVDA** (`refs/nvda/source/addonHandler/__init__.py`): add-ons are full-trust Python in the reader's process,
  installed per user (`_getDefaultAddonPaths`, `:422`) with a `.pendingInstall` stage (`:98`). Compatibility is
  declared (`minimumNVDAVersion`/`lastTestedNVDAVersion`, `:592-596`) against `BACK_COMPAT_TO`
  (`refs/nvda/source/addonAPIVersion.py:23`); each yearly API break disables most add-ons and users override the
  check by hand (`manualOverridesAPIVersion`, `:183-197`). The store records a sha256 per release but there is no
  signature and no sandbox; a local `.nvda-addon` runs with the reader's full power after one confirmation.
  Lessons: per-user install and one explicit confirmation are the right UX; declared compatibility rots, full
  trust is not acceptable, and nothing re-asks when the installed files change.
- **Orca** has no third-party plugin model; app scripts are Python modules in the reader. Nothing to reuse.
- **Browser extensions** (WebExtensions `host_permissions`, match patterns): a site scope is declared in the
  manifest, enforced by the browser, shown at install, and an update that widens hosts asks again. That is the
  model for §2.3 and §2.2.4.
- **VoiceOver**: no third-party scripting of web content; activities and custom rotors are user data. Confirms
  that data-first (ADR-0026 PM-2) is the safe default.

## 2. Decision

### 2.1 Principles

- **TP-1 One mechanism, no special cases.** A local third-party package is a T3 package under the existing tier
  rules. Nothing in this ADR names a site or an application; nothing is compiled in per plugin. First-party and
  third-party packages share one validator, one package digest and one loader; they differ only in **where the
  pin comes from** (compiled in for T2, the user's trust record for T3).
- **TP-2 Nothing runs until the user trusts it.** An untrusted local package is never compiled or instantiated.
- **TP-3 The pin covers every byte the host reads.** Manifest, component and catalogs, under one package digest.
  A changed byte fails closed.
- **TP-4 The host enforces the scope.** A site plugin receives rows only from documents whose origin matches its
  manifest; the plugin is never asked to check.
- **TP-5 The daemon never writes its own trust root.** Trust is written by the user's `gorca plugin` command,
  outside the sandbox; the daemon only reads it.
- **TP-6 Privacy by construction.** Logs carry ids, digests, states and numbers, never content, URLs or hosts.

### 2.2 Packages: location, layout, manifest v2, digest

#### 2.2.1 Location

| Tier | Directory | Pin source |
|---|---|---|
| T2 first-party | `/usr/lib/gorca/addons/<id>/` | `plugins/pins.txt`, compiled in |
| T3 local | `$XDG_DATA_HOME/gorca/plugins/<id>/` (default `~/.local/share/gorca/plugins/<id>/`) | `$XDG_CONFIG_HOME/gorca/plugin-trust.toml` (§2.3) |
| T3-dev | `--ext-dev DIR` (ADR-0026 §2.7, unchanged) | session only |

- **PK-1** The directory name **is** the plugin id; a mismatch with `[plugin] id` refuses the package. Two
  packages with one id are impossible, so the loader's "duplicate plugin id: the first one wins" path goes away.
- **PK-2** One version per id. ADR-0019 §2.8's `addons/<id>/<version>/` plus `current` pointer is **superseded**
  for local packages: there is no previous version to roll back to, and a symlink pointer is exactly the indirection
  PK-4 refuses. A store (ADR-0020) installs through the same `gorca plugin install` into the same layout.
- **PK-3** Install is atomic: `gorca plugin install` validates the source, copies it into
  `$XDG_DATA_HOME/gorca/plugins/.staging-<random>/`, then `renameat2(RENAME_EXCHANGE)` (or `rename` for a new id) and
  removes the old tree. A half-copied package is never visible under its id.

#### 2.2.2 Layout (closed)

```text
<id>/
  manifest.toml          required
  plugin.wasm            required, except for `world = "data"` (K0, r2: slice 12f), where it must be absent
  scopes.toml            only for `world = "data"` packages that declare `[provides] system-scopes` (§2.11.4)
  i18n/<lang>.msg        optional, one per catalog language (today en, ru)
  LICENSE*, README*      optional, ignored by the host but pinned
```

- **PK-4** Any other entry, any symlink, device, FIFO or socket, any directory but `i18n/`, any file above its cap
  (ADR-0026 §2.5.3; catalogs 256 KiB each; package total 16 MiB) refuses the whole package. Files are opened with
  `O_NOFOLLOW`; the walk is anchored to descriptors (the package directory is opened once with
  `O_DIRECTORY | O_NOFOLLOW`, `i18n/` and every file relative to their parent's descriptor, type, owner and mode
  checked with `fstat` on the opened descriptor, no path opened twice). Owner: the user for T3 and dev; **any owner for T2** (first-party packages are installed root-owned, a development tree is
  user-owned, and inside the daemon's user namespace root's files appear as `nobody`; the pin, not the owner, makes a
  T2 package trusted). Never group- or world-writable.
- **PK-5** The loader reads each file **once** into memory, computes the digest over those bytes and uses only
  those bytes afterwards: the catalogs are registered from the verified buffer, never re-read from disk
  (`register_catalogs` changes accordingly). There is no window between check and use.

#### 2.2.3 Package digest (PD-1), one function for T2 and T3

```text
digest = SHA-256( "gorca-package-v1\n"
                  ‖ for each file, sorted by its '/'-separated relative path (bytewise):
                      path ‖ 0x00 ‖ u64_le(len) ‖ SHA-256(contents) )
```

- Independent of mtime, mode and directory order; computable by `sha256sum`-level tools for audit.
- `plugins/pins.txt` moves to `<id> <package digest>` (format line `# gorca-pins v2`); `tools/build-plugins.sh`
  computes it with the same code (`gorca plugin digest <dir>`, §2.6). The `pins.txt` v1 format and the
  "catalogs are not pinned" note are deleted in the same slice (no legacy tail).

#### 2.2.4 Manifest v2

The manifest format of `package.rs` stays; it gains a version key and the fields a third party needs to be
reviewed and attributed. `plugins/telegram-web/manifest.toml` is migrated in the same slice and v1 is then refused.

```toml
manifest-version = 2

[plugin]
id = "example.helpdesk"          # [a-z0-9-]+(\.[a-z0-9-]+)+ , <= 64 B; not `gorca.*`, not `dev.*`, not pinned
name = "Helpdesk"                 # ASCII display name for attribution and review, 1..40 chars (MV-6)
version = "1.4.0"                 # semver, informational
author = "Jane Doe"               # ASCII, <= 80 B, shown in review (MV-6)
world = "site"                    # "site" | "app-module"
class = "interactive"             # optional, ADR-0026 §2.4.7.2 (a prior, never a promise)
min-gorca = "0.12.0"              # behaviour floor (ADR-0019 V-7); ABI compatibility is computed, §2.6
memory-mib = 16                   # <= 16 for every T3

[permissions]
grants = ["read-names", "read-attributes", "contribute-facts"]

[permissions.reasons]             # required for every grant: a key of the package's own catalog
read-names = "reason-read-names"
read-attributes = "reason-read-attributes"
contribute-facts = "reason-facts"

[match]
apps = ["firefox-esr", "firefox", "chromium"]   # verified identities; may be empty for `site`
urls = ["https://helpdesk.example.org/*"]       # required and non-empty for `site`

[[watch]]
id = 1
class = "ticket-row"
```

**Third-party manifest rules (MV-1..MV-7)**, enforced by one validator used by the daemon, `gorca plugin check`
and `gorca plugin trust`:

- **MV-1** `world = "site"` requires a non-empty `urls`. Every pattern's scheme is `https` or `http`. **A third-party
  host is exact: no `*.` wildcard at all** (a manifest lists up to 32 exact hosts). A wildcard is only safe against a
  public-suffix list (`*.co.uk`, `*.com.au`, `*.github.io` and `*.blogspot.com` are one pattern that reads every site
  under that suffix), and a list that goes stale is worse than none, so wildcards for third parties come with the store
  (ADR-0020) and its PSL policy; the PSL question is deferred. First-party manifests keep `*.` wildcards (the pin
  reviews them). `http` is allowed (intranet applications) and flagged in review.
- **MV-2** `world = "app-module"` requires a non-empty `apps` (no "any application" for a third party). r2: every
  `apps` entry must parse as an identity selector of §2.11.1 (MV-8).
- **MV-3** Every declared grant has a reason that resolves in `i18n/en.msg`.
- **MV-4** `pointer` is refused (ADR-0026 QP-5); `act` is allowed only with per-plugin consent (§2.3).
- **MV-5** `memory-mib <= 16`.
- **MV-6** (owner decision, r2) **The plugin `id`, `name` and `author` are ASCII only.** Allowed in `name` and
  `author`: letters `A-Z a-z`, digits, the space and `. - _ ' ( ) &`; anything else (any other script, accents,
  full-width forms, control, format, bidi or zero-width characters, other whitespace) refuses the manifest. These
  are the strings gorca speaks and shows as *who* did something, so a plugin cannot choose an identity that looks
  or sounds like the system in another script. The comparison is simple: ASCII case folding, spaces and punctuation
  dropped, then the look-alikes that stay inside ASCII (`0` is `o`, `1` is `l`, `rn` is `m`, `vv` is `w`). A `name`
  must not start with "gorca", nor with anything that sounds like it (a small ASCII phonetic fold after the visual one: `ck`, `k`, `q` are `c`, doubled letters collapse, so "Gorka", "Gorqa" and "Gorcka" are refused: speech reads them alike), and must not equal a reserved English cue or system-scope word (the list is in
  `gorca-plugin-host::text`). An `author` is judged by whole words only (a CamelCase join starts a word), so real
  surnames such as "Gorcakova" pass but "Gorca", "Gorca Soft" and "GorcaSoft" do not.
  **Identity is never localized.** The spoken and shown identity of a plugin (M-1 attribution, `explain`, the
  review, the notices) is the ASCII manifest `name` (the id where the name is too long to speak), never a string
  taken from the plugin's own catalog. The ADR defines no localized display names and none may be added to identity
  fields. The *content* a plugin contributes (labels and names of page nodes, its message catalogs, permission
  reasons shown in review) stays fully Unicode, Russian included; only identity fields are restricted.
- **MV-7** Unknown top-level tables or keys refuse the manifest (closed schema; a later version bumps
  `manifest-version`).

### 2.3 Trust

#### 2.3.1 What is pinned and where the record lives

`$XDG_CONFIG_HOME/gorca/plugin-trust.toml` (user configuration, never the binary, never the repository):

```toml
# Written by `gorca plugin`. The daemon only reads this file.
version = 1

[[plugin]]
id = "example.helpdesk"
digest = "sha256:5b1f...e0"       # PD-1 package digest: manifest, component, catalogs
manifest = "sha256:9c42...7a"     # SHA-256 of manifest.toml alone (cheap startup check, §2.3.3)
level = "trusted"                 # closed set; the only value this ADR defines (QL-2)
enabled = true
consent = ["act"]                 # consent-gated permissions confirmed at trust time (ADR-0026 AC-3)
trusted-on = "2026-10-27"         # informational
```

- **TR-1** The pin is the full package digest. The manifest is inside it, so the declared hosts, applications and
  permissions are pinned with the code; widening a host or adding a permission changes the digest.
- **TR-2** The file must be a regular file owned by the user, not group- or world-writable, reached without a
  symlink in its last component. A file that fails this, does not parse, or has an unknown `version` turns **every**
  T3 package off (first-party unaffected), with one spoken notice and one log line. A single record with an unknown
  key or `level` is ignored (that package stays untrusted); the rest of the file applies.
- **TR-3** Same-user threat model (ADR-0026 §2.7): a process of the same user can edit this file, as it can
  present any accessibility tree. The record exists to stop **accidental and silent** changes (a rebuilt or
  replaced package, a synced directory, a tampered download), not a determined same-user adversary.

#### 2.3.2 UX

- **CLI** (the trust writer; same binary, runs in the user's terminal, outside the systemd sandbox):

  | Command | Effect |
  |---|---|
  | `gorca plugin list [--json]` | every local package: id, name, version, world, state (§2.3.3), digest prefix; first-party listed as such |
  | `gorca plugin info <id\|dir>` | the full review: name, author, version, world, hosts or apps, every permission with its reason, `http` hosts flagged, digest, ABI version it imports |
  | `gorca plugin install <dir>` | validate (MV, PK, ABI check), atomic copy (PK-3); never trusts |
  | `gorca plugin trust <id> [--digest <hex>] [--yes]` | prints the review, then asks the user to type the id; writes the record with the digest **it displayed**. Non-interactive use needs both `--yes` and `--digest` equal to the computed digest |
  | `gorca plugin untrust <id>` | removes the record |
  | `gorca plugin enable\|disable <id>` | toggles `enabled` without a new review |
  | `gorca plugin remove <id>` | untrust and delete the package directory |

  Re-trust after a change prints a **diff** against the previously trusted manifest (hosts, apps, permissions,
  world) and says "code changed" when only the component or catalogs differ.
- **Writes**: `plugin-trust.toml` is rewritten atomically (temp file in the same directory, `fsync`, `rename`),
  under an advisory `flock` on `plugin-trust.lock` so two CLI invocations cannot interleave. The writer and parser
  live in one module (`gorca-plugin-host::trust_store`), shared by the CLI and the daemon.
- **Daemon side**: the daemon watches `$XDG_CONFIG_HOME/gorca/` and `$XDG_DATA_HOME/gorca/plugins/` with inotify
  (works on the read-only bind mounts of `ProtectSystem=strict`) and re-evaluates on change, debounced 250 ms. A
  newly trusted package is loaded off the key path; an untrusted, disabled or changed one is stopped at the next
  switch point (ADR-0019 §2.5) and its facts are retracted (source mask, ADR-0024 FS-7).
- **Spoken notices** (each a `report.*` field, owner rule of ADR-0028 §2.2.1; silencing a notice never changes
  behaviour):

  | Field | Default | Text (catalog key) | When |
  |---|---|---|---|
  | `report.addon_found` | on | "New add-on {name} found, not trusted. Use gorca plugin trust to enable it." | once per (id, digest) per session, at discovery |
  | `report.addon_changed` | on | "Add-on {name} changed since you trusted it and was stopped." | once per (id, digest) per session |
  | `report.addon_incompatible` | on | "Add-on {name} needs a rebuild for this gorca version." | once per (id, digest) per session |

  Not report fields (exempt, unchanged): ADR-0026's fault notice ("add-on stopped") and the T3 output attribution
  (M-1); the "trust file unusable" notice of TR-2 (security text, the class ADR-0028 §2.2.1 exempts).
- **No in-reader confirmation in this slice** (QL-1): a spoken yes/no prompt would need the daemon to write its
  own trust root (TP-5) and a dialog surface that keystroke-level input from other processes cannot answer.

#### 2.3.3 Local package state machine

```rust
// gorca-plugin-host::local (paper only)
pub enum LocalState {
    Found,                                   // valid package, no usable trust record: never compiled
    Invalid { reason: RefuseCode },          // MV/PK/size/ownership refusal
    Trusted { digest: Digest },              // record matches the manifest hash; not yet verified in full
    Active { digest: Digest },               // full digest verified, component linked, actors may run
    Disabled,                                // record has enabled = false
    Changed { trusted: Digest },             // manifest hash or full digest differs from the record
    Incompatible { imports: AbiMismatch },   // component does not link against this host (§2.6)
    Quarantined,                             // ADR-0019 §2.5 escalation (disabled in 3 scopes in 10 min)
}
```

| State \ Event | trust record written (matching) | record removed | `enabled=false` / `true` | files change | first matching scope opens: verify | link check fails | quarantine escalation | daemon start |
|---|---|---|---|---|---|---|---|---|
| `Found` | → `Trusted` | stay | stay | re-validate | — (not run) | — | — | scan |
| `Invalid` | stay (record cannot match an invalid package) | stay | stay | re-validate | — | — | — | scan |
| `Trusted` | stay | → `Found` | → `Disabled` / stay | manifest hash differs → `Changed` | digest ok → compile (cache) → `Active`; differs → `Changed` | → `Incompatible` | — | manifest hash check |
| `Active` | stay | stop at switch point, retract → `Found` | stop, retract → `Disabled` / stay | stop, retract → re-scan (→ `Changed` or `Trusted`) | stay | — | → `Quarantined` | — |
| `Disabled` | stay | → `Found` | stay / → `Trusted` | re-validate | — | — | — | scan |
| `Changed` | new digest → `Trusted` | → `Found` | stay | re-validate (back to the trusted bytes → `Trusted`) | — | — | — | scan |
| `Incompatible` | new digest → `Trusted` | → `Found` | stay | re-validate | — | — | — | re-check after a gorca upgrade |
| `Quarantined` | new digest → `Trusted` | → `Found` | `enable` → `Trusted` | re-validate | — | — | — | stays for the session |

- **LS-1** No code of a package runs outside `Active`, and nothing is compiled outside `Trusted → Active`
  (Cranelift never parses an untrusted component).
- **LS-2** Startup reads only the manifests (≤ 64 KiB each) and checks their hash against the record, so matching
  can start at once; the full digest is verified at first activation from the bytes then loaded (PK-5). Startup
  cost is independent of component sizes.
- **LS-3** `Incompatible` is not a fault: no strike, no backoff, one notice. A component that links but traps is
  the ordinary ADR-0026 §2.5.4 fault path.
- **LS-4** Every state is visible in `gorca plugin list` and in the diagnostics bundle (ids and states only, §2.7).

### 2.4 Scope enforcement (host-side)

- **SC-1 Origin, not string.** A site plugin's scope opens only for a document whose top-level URL matches one of
  its patterns under `urlmatch` (scheme exact, host lower-cased and IDN-punycoded, port defaulted, userinfo never
  matches). The **security boundary is the origin** (scheme, host, port); the path part of a pattern narrows
  relevance only (same-origin pages can read each other in the browser anyway).
- **SC-2 Generation binding.** A scope is bound to `(doc actor, document generation, origin)`. On a document
  `Reset` (navigation), every URL-scoped scope of that document is closed **before** the new generation's first
  row is published to any plugin job, and reopens only when the new URL is known and matches. Rows carry their
  generation; the host refuses a job, a read or a fact whose generation differs from the scope's (counted, never a
  plugin fault). This replaces the r5.1 "open late and replay" with a check that holds by construction.
- **SC-3 Nested documents are opaque.** A nested document node (iframe, frame, embedded document) inside a scope's
  tree is a **frame boundary**. Its origin is read once (one `Document.GetAttributes` with a deadline, background)
  and cached per generation. Until known, and whenever it does not match the scope's origin, the frame's subtree is
  treated exactly like a secret subtree (ADR-0026 AC-1): absent from every read, never matched by a `[[watch]]` or
  a selector, and facts, actions or synthetic nodes targeting it are rejected. `about:blank`, `srcdoc`, `data:` and
  `blob:` frames are opaque (their inherited origin cannot be verified from the tree). r2: this is one case of the
  general **foreign boundary** of §2.11.2 (`Boundary::Frame`); 12b builds the general type.
- **SC-4 Verified identity.** An application whose identity has no T3-grade evidence gets no T3 plugin. r2: the
  evidence classes, the selector syntax of `apps` and the flatpak rule are §2.11.1; they apply to site and app
  plugins alike (a site plugin may name `flatpak:<id>` for a flatpak browser). Comparison is case-sensitive.
- **SC-5 Documents belong to document scopes.** An application scope's view (K1, any tier) stops at embedded
  document nodes the way SC-3 stops a site scope at a foreign frame: web content is reachable only through a
  document scope, so an app-module plugin matched to a browser sees the browser's own UI and nothing of any page.
- **SC-6 App-scoped third-party plugins (K1)** are designed in §2.11 (r2). Until slices 12f and 12g are merged,
  a `Trusted` app-module package stays in state `Trusted` with the reason `awaiting-app-scopes` (no refusal, no
  re-trust needed later): the scope classifier returns `Unknown` for every application scope (SY-1), and T3 code
  runs only on `Ordinary` scopes. The same code then activates it; there is no separate path.
- **SC-7 Per-scope cap.** At most 8 third-party plugins are activated per scope (ordered by id); the rest are
  listed as `over per-scope limit` in `explain` and `gorca plugin list --scope`. This keeps SPS within its 32
  tracked plugins per scope with room for first-party.
- **SC-8 Matching scales.** The loader builds a host index from all `Trusted`/`Active` site manifests: exact hosts in
  a hash map, first-party `*.` patterns in a reversed-label trie (third-party hosts are exact, MV-1). A scope open
  costs one lookup per label of the document host plus the path checks of the candidates, independent of the number
  of installed packages.

### 2.5 Tier and limits

Local packages map onto ADR-0026 tiers without a new tier:

| | Local, untrusted (`Found`) | Local, user-trusted (`Active`) = **T3-trusted** |
|---|---|---|
| Runs | never; not compiled | yes, in the scopes of §2.4 |
| Facts (ADR-0026 §2.6) | — | S1 patches and `hide` plain but **tainted** (PF-5); `inferred` at S4 capped `Probable` |
| Synthetic nodes (ADR-0029) | — | containers built, tainted, attributed in `explain`; never buttons |
| Virtual actions (ADR-0028) | — | menu-only, attributed, `act` only with consent; never pointer, keys or Enter (VA-5). Proposed (ADR-0032 §4.5, QW-9/QW-10): `keys` and `hover` with consent under KS-1..KS-9, inside the scope; pointer clicks and Enter still never |
| Keys (KB-1..KB-4) | — | gorca-modifier chords only, inactive in editable, terminal (r2, AP-3) and secret focus |
| Input policy (ADR-0032) | — | item focus and pass sets allowed (releasing a key binds nothing; PK-2, PK-4 limits); never in system scopes |
| Output (M-1) | — | attributed by `name`, 1 per 2 s, never interrupt |
| SPS labels | — | **L-2**: `v <= 0.5`, ≤ 1 hot place per keypress, hold ≤ 100 µs, ordered last, never waited when clipped |
| Warm (§2.4.8.3) | — | O-1, O-2 as every tier; **O-3 allowed** (P-2: trusted = first-party for O-3) **only outside focus-mode focus** (r2, AP-4), counted in the one-third-party-per-occasion cap |
| Residency (§2.4.8.7) | — | only if `class = "interactive"` **and** within the third-party residency share (RS-1) |
| W-lane instance | — | **fresh instance per `derive` call** (PF-1 for a party we cannot CI-test; r5 note 11) |
| Memory | — | 16 MiB per instance, inside the 512 MiB total |
| Worker placement | — | background-class worker (efficiency cores under `placement = "auto"`) |
| System scopes | — | never: SS-1..SS-5 (SY-1, §2.11.3) |
| Faults | — | ADR-0026 §2.5.4 unchanged; escalation → `Quarantined`; no rollback (no previous version) |

- **LT-1 (resolves an ADR-0026 inconsistency)** L-2 says every third party, "including user-trusted", has
  `v <= 0.5`; L-3 says "trusted `v <= 0.75`". This ADR applies **L-2**: a user-trusted package is still a third
  party, and first-party plugins must keep their place in front. L-3's "trusted" clause is struck (ADR-0026 r9
  pointer). QL-6 asks the owner to confirm.
- **LT-2 Fresh instance per call.** W-lane `derive` runs on an instance created from the cached `InstancePre` for
  that call (3-9 µs measured, `docs/reports/wasm-plugin-cost-spike.md`) and dropped after it; with the pooling
  allocator the memory reset is a `madvise`. The cost is charged to the plugin's own wall time and histogram, never
  to the writer. `warm` keeps its value for code (icache, TLB, `.cwasm` pages), not for guest heap. R-lane calls
  (commands, reactor; ADR-0026 M18a-5) keep a per-scope instance: commands are user-driven and stateful by nature,
  and their output is attributed.
- **RS-1 Residency share.** Third-party residency draws from the startup budget (32 MiB, 50 ms) **after** every
  first-party resident plugin, ordered by decayed activation count (a package never activated is never resident),
  then id. Beyond the budget a trusted `interactive` package is on-demand. Hundreds of trusted packages therefore
  cost startup nothing beyond manifest reads (LS-2). As implemented (2026-12-21): the count is noted once per
  opened scope (after the T3 cap of 8 and a successful actor start), decays with a 24 h half-life, saturates at
  1024 and is kept per id across entry reloads; the planner remains a diagnostics view until startup adoption is
  wired (per-scope actors stay on demand).
- **SY-1 System scopes for site plugins.** No third-party code ever matches, reads, targets, binds or speaks in
  SS-1..SS-5 (§2.11.3). Site plugins (12b) need **no** `system-scopes` package, because:
  a document scope of a verified browser is never SS-1, SS-2, SS-4 or SS-5 (those are Shell, prompter, consent, gorca and terminal
  scopes, which are application scopes); SS-3 (secret nodes) is enforced per node today and extended to
  foreign frames (SC-3). The classifier is written as a fail-closed function
  `classify(scope) -> Ordinary | System(kind) | Unknown`, where v0 returns `Ordinary` for document scopes with SS-3
  per node and `Unknown` for every application scope; T3 runs only on `Ordinary`.
- **SY-2** The `gorca.system-scopes` package (§2.11.4, slice 12f) replaces the v0 classifier's `Unknown` for
  application scopes with data-driven answers; SC-6 then lifts without a code path of its own. If the package fails
  to load, the classifier returns `Unknown` for every application scope and keeps per-node SS-3 for documents, which
  is this slice's behaviour (fail closed).

### 2.6 Authoring outside the repository

- **AU-1 The SDK comes from the binary.** `gorca plugin sdk --out DIR` writes the WIT package the binary was built
  against (embedded with `include_str!` from `wit/gorca-ext-<ver>/`), a generated `codes.rs` with the registry
  constants (same source as `crates/gorca-ext-api/codes.snapshot`; no hand-written `ROLE_HEADING = 28`), and the
  manifest schema. The SDK is MIT OR Apache-2.0, like `gorca-ext-api`, so a private plugin carries no GPL
  obligation from the interface (QL-8).
- **AU-2 `gorca plugin new <id> --site <pattern>`** scaffolds a standalone cargo project (its own `[workspace]`,
  `crate-type = ["cdylib"]`, `wit-bindgen` pinned to the version the first-party plugins use, release profile of
  `plugins/telegram-web/Cargo.toml`), a v2 manifest, `i18n/en.msg` with the permission reasons, and the SDK files
  from AU-1.
- **AU-3 `gorca plugin build [DIR] [--install] [--trust]`** runs `cargo build --release --target wasm32-wasip2` (it
  checks for the target and prints the `rustup target add` line when missing; gorca never installs toolchains),
  assembles `dist/<id>/` in the closed layout, runs `check`, prints the digest. `--install --trust` chains PK-3 and
  the trust review for the author's own loop; the review still requires typing the id.
- **AU-4 `gorca plugin check <dir>`** = the daemon's validator (MV, PK) + an **ABI check**: compile with the
  daemon's engine configuration and run the host `Linker`'s type check (`instantiate_pre`, no instantiation).
  Compatibility is **computed** (ADR-0019 V-7): the result names the imported `gorca:ext@x.y.z` package and every
  missing or mistyped import. `min-gorca` is a behaviour floor only.
- **AU-5 Version policy.** Before 1.0 there is no compatibility path between minors (owner rule 2026-10-25,
  ADR-0028 §2.6): a 0.10 plugin is `Incompatible` on a 0.11 daemon and must be rebuilt, which changes its digest and
  needs a re-trust (with the diff of §2.3.2). From 1.0, ADR-0019 V-5 applies (previous major linked for 24 months).
- **AU-6 Dev loop.** `gorca --ext-dev DIR` (T3-dev, `dev.<id>`, session-only trust, reload on change) stays the
  inner loop; `build --install --trust` is the outer one. A developer guide `docs/guide/writing-a-plugin.md` (tech
  writer, slice 12d) documents both with a neutral example site.

### 2.7 Privacy guarantees (logging)

- **LG-1 Allowed**: plugin id, version, digest prefix (12 hex), `LocalState` and refusal codes, world, tier,
  pattern **index** (`pattern=#2`), counters, durations, fault kinds, wasm function indices, sizes and lengths.
- **LG-2 Never**: document URLs, hosts, paths or queries; manifest URL patterns or hosts; node names, text,
  attributes or values; fact values (kind and length only, ADR-0026 §2.7); `diag.log` text (length only);
  permission reason text; wasmtime error messages of a T3 call (reduced to fault kind + function index, since a
  trap message can carry guest strings).
- **LG-3** The CLI may print everything to the user's terminal (it is the user's own review); it writes nothing to
  the journal.
- **LG-4** The diagnostics bundle (Phase 3 M11, planned ADR-0013) lists third-party packages by id, version, digest prefix, state
  and fault counters only. `explain` (an interactive, user-facing surface) attributes facts by id and may show
  values, as today; the `debug.explain_last` log stays gated by `GORCA_EXPLAIN_TEXT`.
- **LG-5** The guest has no stdio (the WASI shim traps it), so a panic message cannot reach a log.
- The plugin id is chosen by the author; the guide says to pick an id that does not reveal a private site.

### 2.8 The systemd sandbox

- **SB-1** The daemon needs **no write path for trust** (TP-5): it reads `plugin-trust.toml` and the package
  directory through the read-only view `ProtectSystem=strict` already gives it.
- **SB-2** The unit gains `CacheDirectory=gorca` so the `.cwasm` cache (`~/.cache/gorca/plugins-cwasm`, ADR-0027) is
  writable; today every start compiles (8-31 ms per plugin, off the key path, but on every first activation). The
  cache's own rules (0700, HMAC, key = package digest ‖ `precompile_compatibility_hash`) are unchanged; the key
  moves from the component sha256 to the PD-1 digest.
- **SB-3** The `storage` permission (state directory, 1 MiB) stays unusable for every tier until M11's
  `StateDirectory=gorca` lands; the validator accepts the declaration.

### 2.9 What is deleted (no legacy tails)

`PluginOptions::allow_sideloaded` (tests write a trust record instead), the refusal branch at `plugins.rs:706-718`,
`Source::Sideloaded` (renamed `Source::User`), `pins.txt` v1 and the component-only pin, the duplicate-id path,
the "open late and replay" scoping of r5.1 P-1 (replaced by SC-2), manifest v1, and the `GORCA_PLUGINS_URL_EXTRA`
knob for any tier but T2 and T3-dev (a trusted manifest is the only scope source of a T3 package).

### 2.10 Slices and gates

| Slice | Content | Gate (all must pass, plus the Rust gates of `local-project-instructions.md`) |
|---|---|---|
| **12a** | PD-1 digest, closed layout PK-1..PK-5, manifest v2 + MV-1..MV-7 validator, `pins.txt` v2, telegram-web migrated, catalogs from verified bytes (implemented, branch `worktree-agent-a1ab6774c1849fb21`, in review) | G-1, G-2, G-3; first-party e2e unchanged |
| **12b** (implemented, branch `m18a-12bc`; SC-3 as the fail-closed variant: every nested document is opaque to a third party, the per-frame origin read is not done; activation is eager at scan, off the key path, lazy activation is 12e) | `trust_store` reader/writer, `LocalState` machine, daemon loads `Active` T3 site packages, inotify, SC-1..SC-4, SC-6..SC-8, SY-1 classifier v0, LT-2 fresh instance, LG rules, §2.9 deletions. **Types for both scope kinds** (§2.11.7): `IdSelector`, `ScopeKey::{Document, App}`, `Boundary`, `classify -> Ordinary \| System \| Unknown`, the identity index, `awaiting-app-scopes` | G-4..G-11, G-14 |
| **12c** (implemented, branch `m18a-12bc`) | `gorca plugin` CLI: list, info, install, trust, untrust, enable, disable, remove, check, digest | G-12, G-13 |
| **12d** (implemented) | SDK (AU-1..AU-4), `new`, `build`, developer guide, fixture plugin built from outside the workspace | G-15 |
| **12e** (implemented: notices and RS-1 plan; startup adoption remains per scope) | `report.addon_*` notices, RS-1 residency share, `CacheDirectory=gorca` | G-16, G-17 |
| **12f** (implemented) | K0 `world = "data"` for T2, the `gorca.system-scopes` package (`scopes.toml`, §2.11.4), core `sysscope` mechanism for SS-0..SS-4 (process classes, uid rule, fail closed) | G-18..G-20 |
| **12g** (implemented, review fixes 2026-12-21) | identity evidence (§2.11.1: `exe:` paths, desktop attestation, interpreters, flatpak proxy peers), application scopes AS-1..AS-5 with `Boundary::{Peer, Document}` (absorbs SC-5), `[[watch]] role / accessible-id`, AP-1..AP-8; T3 app plugins activate on `Ordinary` application scopes **without a terminal node** | G-21..G-25 |
| **12h** (deferred by the owner; not in 0.3.0–0.3.2) | SS-5 credential entry in terminals (no-echo signal + foreground-program signal, identity helper `FG` request); T3 app plugins then also activate on scopes that contain a terminal node | G-26..G-28 |

Order: 12a → 12b → 12c (12c's `trust` is needed for the owner's site plugin, so 12b+12c land together for him); 12d
and 12e in parallel after 12b. App plugins: 12f (may start after 12b, in parallel with 12c..12e) → 12g → 12h. SC-3
(frame origins) is the riskiest item of 12b; if its per-frame origin read slips, 12b ships with **all** nested
documents opaque to T3 (fail closed) and the read lands later. Until 12h, an application scope whose tree contains a
node with role `terminal` classifies `Unknown` for T3 (fail closed), so 12g never needs SS-5 to be safe.

**Slice status (2026-12-21):**

| Slice | Status | Notes |
|---|---|---|
| 12a | Done | PD-1 digest, closed layout, manifest v2 + MV-1..MV-7, pins v2, telegram-web migrated, catalogs from verified bytes |
| 12b | Done | Trust store, `LocalState`, hot reload (inotify), host-side origin generation binding, fail-closed opaque frames (SC-3 fail-closed variant), fresh instance per call; types for both scope kinds |
| 12c | Done | `gorca plugin` CLI (list, info, install, trust, untrust, enable, disable, remove, check, digest) |
| 12d | Done | SDK, `new`, `build`, developer guide, fixture plugin outside the workspace |
| 12e | Done (planner diagnostics-only) | `report.addon_*` notices, RS-1 decayed activation ledger and residency plan, `CacheDirectory=gorca`; startup adoption still on demand |
| 12f | Done | `world = "data"` for T2, `gorca.system-scopes` package, core `sysscope` mechanism SS-0..SS-4 |
| 12g | Partial / done with explicit limits (r2/r3 review fixes 2026-12-21) | Identity evidence, application scopes AS-1..AS-5, `Boundary::Document` (app-actor opaque Document/DocumentWeb/Iframe subtrees, child-before-root and parent-absent replies fail-closed, stale row-attribute/`dom_id` invalidation, bounded cache-dump `AccessibleId` lookups) and `Boundary::Peer` (connector foreign-ref cut), `[[watch]]` role/accessible-id, AP-1..AP-8. G-21..G-25 remain partial and are annotated as such: G-21 desktop attestation is unwired (`verified_evidence` does not call it; argv[0] trust/fd checks pending wiring), G-22 uses synthetic two-scope fixtures (not a two-process GTK fixture), G-23 has core Document/boundary probe regressions plus a fake-app connector peer test (no cross-process embed/portal dialog), G-24 tests flatpak identity on strings (no synthetic `/proc` tree; live V-1 probe `#[ignore]`), G-25 covers post-terminal 10k upserts only (no pre-terminal storm or keypress ΔP99 measurement). App-scope `[[input]]`/`[[pass-keys]]` are explicitly unsupported and inert (document scopes only); pre-terminal T3 window (probe D) documented as SS-5/12h residual; startup adoption and helper canonical-path/desktop wire remain open |
| 12h | Deferred (not in 0.3.0–0.3.2) | SS-5 credential entry in terminals; the owner parked terminal password handling on 2026-10-27 and third-party plugins stay off terminal apps until a new design (`docs/design-compare/terminal-secrets/`) |

**Gates (CI, no network, temp `XDG_DATA_HOME`/`XDG_CONFIG_HOME`/`XDG_CACHE_HOME` per test):** the fixture is a
third-party site plugin `example.fixture-site` (source under `tests/fixtures/plugins/fixture-site/`, a standalone
cargo project; its `.wasm` is committed beside it as a golden component and CI rebuilds and compares it) whose
manifest targets `http://127.0.0.1/*` and whose `derive` names a watched node and keeps a counter in linear memory.

| Gate | Test |
|---|---|
| G-1 | PD-1 golden vectors; digest independent of mtime/mode/readdir order; every single-byte change in any file changes it |
| G-2 | layout fuzz: extra file, symlink (file and dir), FIFO, nested dir, oversized catalog, group-writable file, wrong owner → refused with its code; 0 panics (cargo-fuzz 10 min in the nightly job) |
| G-3 | MV-1..MV-7 table test: every third-party wildcard (`*.org`, `*.co.uk`, `*.github.io`, `*.example.org`), `*`, IP wildcard, non-ASCII names and authors (zero-width, bidi, fullwidth, NBSP, Cyrillic), ASCII spoofs (`G0rca`, `Err0r`, `Systern`), reason that the catalog parser drops, nesting depth, empty `urls`, empty `apps` for app-module, missing reason, `pointer`, `memory-mib = 32`, `gorca.` / `dev.` ids, name "gorca helper", unknown key |
| G-4 | untrusted package present: listed `Found`, the engine's compile counter and the cache directory unchanged, no actor created; first-party plugin still produces its facts |
| G-5 | trusted via `trust_store` (the CLI's function): `Active`, fact admitted at S1 **tainted**, attributed to `example.fixture-site` in `explain`, on a mock document at `http://127.0.0.1:<port>/` |
| G-6 | tamper each file after trust (manifest, wasm, catalog, add README) → `Changed`, facts retracted within one switch point, notice once; restoring the bytes → `Trusted` again |
| G-7 | origin matrix: other host, other port, `https` vs `http`, `127.0.0.1.evil.test`, userinfo, IDN look-alike → no job, no read, 0 rows delivered |
| G-8 | navigation A (matching) → B (not) in one doc actor, with B's first block published before its URL: 0 rows of generation B delivered (row-level assertion on the host side) |
| G-9 | cross-origin iframe (and `srcdoc`, `about:blank`) inside a matching document: subtree absent from reads, `[[watch]]` never matches it, a fact targeting it rejected; same-origin iframe visible after its origin read |
| G-10 | unverified identity, app-module T3 before 12f/12g (`Trusted`, reason `awaiting-app-scopes`, 0 actors), trust file group-writable / symlink / unparsable (TR-2: all T3 off, T2 on) |
| G-11 | log capture over G-5..G-9 with a marker string in the URL, the host, node text, a fact value, a `diag.log` line and a forced trap: the marker and the host never appear in captured logs |
| G-12 | CLI round trip in temp dirs: install → `Found`; `trust --yes` without `--digest` refused; with a wrong digest refused; with the right one `Active`; `disable`, `enable`, `untrust`, `remove`; two concurrent `trust` invocations leave a valid file |
| G-13 | `check` on a component importing an unknown `gorca:ext` version or function → `Incompatible` with the missing import named; daemon state `Incompatible`, 0 strikes |
| G-14 | PF-1: the fixture's counter does not change its facts across 1 000 identical `derive` calls (fresh instance per call); SPS property test: a trusted T3 never has `v > 0.5`, never precedes a non-third-party job, ≤ 1 hot place per keypress, ≤ 8 T3 per scope |
| G-15 | `gorca plugin new` + `build` in a temp dir outside the repository (CI job with the wasm32-wasip2 target) produce a package that passes `check` and loads in G-5's harness |
| G-16 | each `report.addon_*` field off: no speech, state transitions identical |
| G-17 | scale: 1 000 trusted site packages with distinct exact hosts and 200 declaring the same exact host (generated manifests, one shared component) — see metrics |
| G-18 | `gorca.system-scopes` missing, pin mismatch, unparsable `scopes.toml`, or a T3 package declaring `[provides]`: every application scope `Unknown`, 0 T3 app actors; site plugins and first-party plugins unaffected |
| G-19 | classifier table on fixture peers (identities from a test `scopes.toml`): shell, auth prompter, consent UI, gorca, a peer of another uid, an interpreter-only identity, no evidence → `System`/`Unknown`; an ordinary verified application → `Ordinary` |
| G-20 | MV-9: a T3 manifest naming an identity of any process class (or an interpreter) in `apps` is `Invalid` at `check`, at `trust` and at activation (the package data may change after trust) |
| G-21 | identity matrix: binary copy under `$HOME`, `unshare` impostor, interpreter without attestation, desktop id whose `.desktop` is user-writable or under `~/.local/share`, spoofed `app-gnome-*` scope without a system `.desktop`, spoofed AT-SPI name, `comm` and `cmdline` → not matched; the genuine `exe`, `exe:` path, `snap:`, `desktop:` cases → matched |
| G-22 | multi-process fixture (two GTK processes in one systemd scope, the second a different executable): a plugin naming only the first never receives a row of the second; naming both yields two scopes, one per peer |
| G-23 | `Boundary::Peer` (a cross-process embed and a portal dialog transient for the application's window) and `Boundary::Document` (an app plugin on a browser): subtree absent from reads and selectors, facts rejected |
| G-24 | flatpak: unit test over a synthetic `/proc` tree for the proxy-peer rule (AS-4); `#[ignore]` live probe against a real flatpak when one is installed (verification V-1, §6) |
| G-25 | storm: 10 k text-change events/s on a watched terminal-like node, T3 app plugin active: 0 `derive` calls caused by text changes alone, keypress ΔP99 ≤ 0.3 ms; property test over event logs: no O-3 warm for a third party while focus is editable or terminal |
| G-26 | private session, VTE fixture running `read -s`: `CredentialEntry` before the second key; T3 jobs, output, bindings and warms 0 while it lasts; leaves when typed keys echo again |
| G-27 | foreground signal: the fixture terminal's child runs a program named in a test `credential-programs` list → `CredentialEntry` for the scope; a terminal whose shells are not its children (host-spawned) falls back to the no-echo signal |
| G-28 | before 12h (feature off): a scope containing a `terminal` node classifies `Unknown` for T3 |

Private-session e2e (headless Shell, own bus, Firefox; the harness of the existing M8-TG telegram e2e): the fixture plugin on a localhost
page is spoken after `gorca plugin trust`, silent after `untrust`, stopped after a file change, and silent on a
cross-origin iframe inside the page.

### 2.11 Application-scoped third-party plugins (r2)

The owner's answer to QL-3: third-party plugins for applications are designed now. Everything in §2.2-§2.9
(packages, digest, trust, CLI, logging, the T3-trusted tier) applies unchanged; this section adds what an
application scope needs that a document scope does not.

#### 2.11.1 Identity: what a manifest declares, what the host verifies

The identity helper (`gorca --identity-helper`, `crates/gorca-connector-atspi/src/proc.rs:207`
`verified_identity`; `docs/reports/2026-10-26-linux-platform-identity-helper.md`) answers per `(pid, start)` from
outside the sandbox. r2 names the evidence classes and what each may be used for:

| Evidence (`IdEvidence`) | How it is established | Identity string | T3-grade |
|---|---|---|---|
| `Exe` | `/proc/<pid>/exe` canonical, live, under `/usr` or `/opt`, every component root-owned and not writable by others, same device and inode in gorca's mount namespace, process in gorca's mount namespace (unchanged) | executable file name, and its canonical path | yes, **unless the file name is on the `interpreters` list** (§2.11.4): `python3`, `gjs-console`, `perl`, `node`, `java`, ... host many applications and identify none |
| `Snap` | AppArmor label `snap.<name>.<app> (enforce)` + inode check (unchanged) | `snap:<name>` | yes |
| `Flatpak` | `.flatpak-info` through `/proc/<pid>/root` agrees with the systemd scope `app-flatpak-<id>-<n>.scope` (unchanged), and `<id>` is an installed flatpak application (system `/var/lib/flatpak/app/<id>` or user `~/.local/share/flatpak/app/<id>`) | `flatpak:<id>` | **yes (r2, QL-10)** |
| `Desktop` (new) | for an `Exe` on the `interpreters` list: the process's systemd scope is `app-<launcher>-<desktop id>-<n>.scope` (`app-gnome-...` when the Shell launched it), `<desktop id>.desktop` exists in a **root-owned** `$XDG_DATA_DIRS/applications` (never `~/.local/share`), its `Exec=` program resolves to a root-owned file under `/usr` or `/opt`, and the parsed `Exec=` pattern (quoted arguments and field codes) matches the process's full argument vector with `argv[0]` being that program | `desktop:<desktop id>` | **yes (r2, QL-11)**; matcher hardened 2026-12-21, not yet wired into `verified_evidence` (the connector lacks the `interpreters` list) |
| self-reported | AT-SPI application name, toolkit name and version, D-Bus name, Wayland `app_id`, `comm`, `cmdline` alone | — | **never**: display only |

*Threat-model consequence (amends ADR-0026 §2.7 "Consequence").* ADR-0026 served sandboxed-unverified (flatpak)
applications first-party, non-URL plugins only. Every class above can be forged by a same-user process (a user
namespace for `.flatpak-info`, `systemd-run --scope` for the scope name), and what the forger gains is a plugin
running on **its own** content: scope rules (one scope = one peer, §2.11.2) keep every other application's content
out. The security properties therefore do not rest on identity: process scope (AS-1..AS-5) and system scopes
(§2.11.3, keyed on `Exe` evidence of root-owned binaries, which no same-user process can produce) carry them. Identity
only stops accidental and cheap misattribution, which `Flatpak` and `Desktop` evidence do as well as `Exe`.
Self-reported names fail even that, so they are never used.

**Manifest selectors (MV-8, additive to 12a's `[match] apps` strings):**

| Selector | Matches | Example |
|---|---|---|
| bare name (unchanged meaning) | `Exe` file name | `"gedit"` |
| `exe:<canonical path>` | `Exe` canonical path, exact | `"exe:/usr/lib/example/example-helper"` |
| `snap:<name>` | `Snap` | `"snap:example"` |
| `flatpak:<app id>` | `Flatpak` | `"flatpak:org.example.App"` |
| `desktop:<desktop id>` | `Desktop` | `"desktop:org.example.App"` |

- **MV-8** Every `apps` entry parses as one selector (12b parses them into `IdSelector`; telegram-web's bare names
  stay valid). No wildcards.
- **MV-9** A T3 `apps` entry naming an interpreter, or an identity listed in any process class of `scopes.toml`, is
  refused (`Invalid`, reason `system-identity`). Checked at `check`, at `trust` and again at activation, because the
  system-scopes data can change after trust.

#### 2.11.2 Scope: the matched application's processes only

- **AS-1 One scope per peer.** An application scope is one AT-SPI bus peer (one accessible application, one
  application actor, ADR-0001) whose own evidence matches a selector of the plugin. Every peer is verified on its own
  (`(pid, start)` key, pidfd from `GetConnectionCredentials`); nothing is inherited from a sibling.
- **AS-2 Multi-process applications.** Each peer of the application gets its own scope and its own instances when it
  matches; the application group (`group_key`, `proc.rs:25`: systemd scope cgroup, else process group) is used only
  to list the peers in `explain`, never to grant access. A helper process with another executable is in scope only
  if the manifest names it too (`exe:` selector). Plugin state is per scope (W lane: per call, LT-2), so nothing is
  shared across processes.
- **AS-3 Foreign boundaries.** The scope's view contains only nodes owned by its peer. Every reference that leaves the
  peer (parent pointer to the desktop root, `Embeds`/`EmbeddedBy` relations, socket/plug embedding, a dialog of
  another process that is transient for the application's window, such as a portal file chooser) is a
  `Boundary::Peer`; an embedded web document is a `Boundary::Document` (SC-5); both are opaque exactly like a secret
  subtree (AC-1): absent from reads, never crossed by a selector or `[[watch]]`, facts, actions and synthetic nodes
  targeting them rejected.
- **AS-4 Flatpak applications.** A flatpak application reaches the accessibility bus through its D-Bus proxy, so the
  bus peer whose credentials the broker reports may be the proxy rather than the application process. Flatpak binds
  the same `.flatpak-info` into the proxy's sandbox and starts it in the application's scope (this is how portals
  identify flatpak callers), so the `Flatpak` rule applies to the peer as reported, whichever process it is. The
  scope is still that one peer (AS-1). Verification V-1 (§6) confirms this on a real flatpak before 12g merges; if it
  fails, flatpak applications stay `Unknown` (fail closed) and the rule is revised.
- **AS-5 Lifetime.** A scope closes when its peer leaves the bus or its `(pid, start)` dies; its facts are retracted
  (ADR-0024 FS-7). A new process with a reused pid is a new peer and is verified anew.

#### 2.11.3 System scopes, precisely (amends ADR-0026 §2.7 SS-1..SS-4, adds SS-0 and SS-5)

No third-party code (T3 at any level, including T3-dev) matches, reads, targets, binds keys in, warms in or speaks
over a system scope. First-party plugins may (ADR-0026 P-4 needs the Shell).

| Id | System scope | Detection (mechanism in core) | Data (in `gorca.system-scopes`) |
|---|---|---|---|
| **SS-0** | **unknown**: an application scope with no T3-grade evidence, a peer whose uid differs from gorca's (a greeter or another user's session), or any scope while the package is not loaded | uid from `GetConnectionCredentials`; evidence from the helper | — |
| **SS-1** | **authentication**: polkit agents outside the Shell, the keyring and GCR prompters, pinentry dialogs, SSH and sudo askpass helpers | whole process, by `Exe`/`Snap`/`Flatpak` evidence | `process.auth` |
| **SS-2** | **the desktop shell and consent UI**: the whole `gnome-shell` process (top bar, overview, notifications, OSDs, every modal dialog including the Shell's polkit, keyring and network-secret prompts, end-session dialogs, the lock screen and the unlock dialog), and the portal back ends whose dialogs grant access (file chooser, screenshot and screencast, remote desktop consent) | whole process | `process.shell`, `process.consent` |
| **SS-3** | **secret nodes**: password and other secret nodes and their subtrees, in any application; while focus is on one, no T3 code runs on that scope's focus slice (unchanged) | per node (state and role) | — |
| **SS-4** | **gorca itself**: the gorca process and any gorca UI process (the Shell helper runs inside the Shell and is SS-2) | whole process | `process.gorca` |
| **SS-5** | **credential entry in a terminal** (new, §2.11.5) | per terminal application, by state machine | `terminal.credential-programs` |

- **SC-W Whole process, not window matching.** r2 widens ADR-0026's SS-2 ("Shell modal dialogs") to the whole Shell
  process for third parties: no third-party use case needs the Shell (its polish is the first-party P-4), and a
  dialog's modality and role are self-reported, so window matching is an attack surface that whole-process
  classification does not have. The login screen is never on the user's bus; if a greeter's peer ever appears it is
  SS-0 by uid.
- **SY-3 Ownership.** The **mechanism** is core (`gorca-plugin-host::sysscope`: evidence classes, the uid rule,
  per-node SS-3, boundaries, the SS-5 state machine, `classify`), with no application names. The **names** are data
  in the first-party K0 package `gorca.system-scopes` (`world = "data"`, pinned T2, §2.11.4), because ADR-0026 §2.8's
  lint forbids application names in core and keeps them in packages. The package is always loaded (safe mode
  included), cannot be disabled, and **fails closed**: missing, pin mismatch or a `scopes.toml` that does not parse
  makes every application scope SS-0.
- **SY-4 Prerequisite.** App plugins need the package (12f) before they can load; site plugins do not (SY-1).

#### 2.11.4 The `gorca.system-scopes` package

```toml
# /usr/lib/gorca/addons/gorca.system-scopes/manifest.toml
manifest-version = 2
[plugin]
id = "gorca.system-scopes"
name = "System scopes"
version = "1.0.0"
author = "The gorca authors"
world = "data"                  # K0: no plugin.wasm (PK layout, r2)
min-gorca = "0.12.0"
[provides]
system-scopes = "scopes.toml"   # only a pinned T2 package may provide it; any other provider is refused
```

```toml
# scopes.toml: identity selectors of §2.11.1
schema = 1
[process]
shell   = ["gnome-shell"]
auth    = ["gcr-prompter", "gcr4-prompter", "pinentry-gnome3", "pinentry-gtk-2", "pinentry-qt",
           "ssh-askpass", "gnome-ssh-askpass", "polkit-gnome-authentication-agent-1"]
consent = ["xdg-desktop-portal-gnome", "xdg-desktop-portal-gtk"]
gorca   = ["gorca"]
[terminal]
credential-programs = ["sudo", "su", "doas", "pkexec", "passwd", "chsh", "chfn", "login", "kinit",
                       "cryptsetup", "gpg", "pinentry-curses", "pinentry-tty", "ssh-add", "ssh-keygen"]
[identity]
interpreters = ["python3", "python3.13", "gjs", "gjs-console", "perl", "ruby", "node", "nodejs", "java",
                "mono", "dotnet", "lua", "wish", "tclsh", "sh", "bash", "dash"]
```

The lists are the slice-12f starting point and are reviewed against `refs/gnome-shell/js/ui/components/`
(`polkitAgent.js`, `keyring.js`, `networkAgent.js`), Debian's prompter packages and the portal back ends when 12f is
implemented. Every list is closed data: a name absent from it is an ordinary application, which is why SS-0 and SS-3
stay as structural nets under it.

#### 2.11.5 SS-5: a terminal running sudo (decision)

A password typed into a terminal is not a secret node: the terminal widget does not know that the program behind its
pseudo-terminal turned echo off. gorca detects the state with two generic signals; either one enters it.

- **NE (no echo).** Focus is on a node with role `terminal`; the core's typing-echo correlator (ADR-0007) sees a
  printable key press produce no text insertion in that terminal within 150 ms while the terminal is otherwise live
  (a text or caret event within the last 5 s). Works for every program (including `ssh` and remote prompts) and for
  terminals whose shells are not their children.
- **FG (foreground program).** On focus entry into a terminal application and 100 ms and 500 ms after Enter in it,
  the identity helper answers a new request `FG <tag> <pid> <start>`: for every descendant session of the terminal
  process, the foreground process group (`tpgid` of `/proc/<child>/stat`) and its leader's `Exe` identity; any
  identity on `terminal.credential-programs` enters the state. Results are cached for 1 s. `ssh` is deliberately
  absent (a whole remote session is not a credential prompt; its prompt is caught by NE).

```rust
// gorca-plugin-host::sysscope (paper only), per terminal application scope
pub enum TermCred { Clear, Entry { since: Instant, by: CredSignal } }
pub enum CredSignal { NoEcho, Foreground }
```

| State \ Event | NE: key not echoed | FG: credential program in foreground | key echoed again | FG: none (and NE not active) | focus leaves the application | scope closes |
|---|---|---|---|---|---|---|
| `Clear` | → `Entry{NoEcho}` | → `Entry{Foreground}` | stay | stay | stay | drop |
| `Entry` | stay | stay | if `by = NoEcho` and FG none → `Clear` | if `by = Foreground` → `Clear` | stay (state kept; re-checked on return) | drop |

While `Entry`: no T3 job is dispatched for **any** terminal node of that application (all tabs: the tab-to-pty
mapping is not available over AT-SPI, so the scope pauses as a whole, QL-13), T3 output is suppressed, T3 bindings
are inactive and no T3 warm occurs. T3 facts already admitted stay (no mask churn); jobs resume after `Clear` with the
dirty set accumulated meanwhile. First-party plugins and the core are unaffected. The password itself never reaches
any plugin in either state (it is not echoed and T3 never sees keys, AP-5); SS-5 removes the timing and context
signal around it.

#### 2.11.6 Tier, limits and warm rules for app plugins

- **AP-1** One tier: an `Active` app plugin is T3-trusted with exactly the §2.5 table; the scope kind changes no limit.
- **AP-2 Storms.** A T3 `derive` is never triggered by a text-change event alone (structure, name, state and
  attribute changes of watched nodes trigger it); text is read on demand within the ADR-0026 caps. Per-plugin queue
  ≤ 64, coalesced per node, background-class worker (§2.5). This keeps a terminal or log view at 10 k events/s from
  reaching third-party code at that rate. Application rows are native: their content lives in `name` and
  attributes, row `text` is empty, so AP-2's text-only path covers document scopes and native name changes do
  trigger a derive (as written above).
- **AP-3 Focus-mode applications.** For KB-3, a node with role `terminal` counts as editable: no T3 binding is active
  while focus is on it. T3 commands remain reachable through the core's actions menu and command list (ADR-0028 L4),
  opened by core chords that work in focus mode.
- **AP-4 Warm (amends ADR-0026 P-2).** O-3 never warms a third-party plugin while focus is on an editable or terminal
  node: there Enter, Tab and arrows are input to the application (shell history, completion, editing), so a warm on
  them is a per-keystroke timing signal (ADR-0026 CC-2). O-1 and O-2 are unchanged.
- **AP-5 Typing.** T3 never receives key events (no `observe-typing` in 0.10); typed text reaches it only as echoed
  application text, under `read-text`.
- **AP-6 First-party policy first.** The terminal-policy world (K3, ADR-0018) stays first-party; a T3 app plugin on a
  terminal contributes facts only, and its tainted S1 facts lose to first-party facts by ADR-0026 CR-2.
- **AP-7 Matching.** An identity index (hash map from identity string to plugins) beside the host index of SC-8; one
  lookup per new peer, no matter how many packages are installed. SC-7's cap of 8 T3 plugins per scope applies.
- **AP-8 `[[watch]]` for applications** (additive keys, 12g): `role` (registry role name) and `accessible-id`
  (AT-SPI `AccessibleId`, set by the toolkit from the developer's widget id). A watch needs at least one of `tag`,
  `class`, `aria-role`, `role`, `accessible-id`. Toolkit and application names are not watch keys (self-reported).

#### 2.11.7 Manifest delta against 12a, and what 12b must add

12a implemented: `manifest-version = 2`, `[plugin]` id/name/version/author/world (`site`, `app-module`)/class/
min-gorca/memory-mib, `[permissions]` with reasons, `[match] apps` (strings) and `urls`, `[[watch]] tag/class/
aria-role`, closed schema (MV-7). r2 needs **no manifest-version bump**: every change is an addition, and an older
daemon refuses a manifest that uses one (MV-7), which fails closed.

| Addition | Where | Slice |
|---|---|---|
| `[match] apps` entries parsed as `IdSelector` (MV-8; bare names keep their meaning) | validator, index | **12b** |
| `ScopeKey::{Document { doc, gen, origin }, App { peer, identity }}`, `Boundary::{Frame, Document, Peer, Secret, System}`, `classify(&ScopeKey) -> Ordinary \| System(SsKind) \| Unknown` returning `Unknown` for `App`, `LocalState::Trusted` reason `awaiting-app-scopes`, identity index (built, unused) | plugin host, daemon | **12b** |
| `world = "data"`, `[provides] system-scopes`, `scopes.toml` in the closed layout (T2 only) | layout, validator | 12f |
| MV-9 against the loaded `scopes.toml` | validator | 12f |
| `IdEvidence::{Exe, Snap, Flatpak, Desktop}` with the helper reply carrying class and canonical path | connector, helper | 12g |
| `[[watch]] role`, `accessible-id` | validator, prefilter | 12g |
| helper request `FG`, `TermCred` machine | helper, sysscope | 12h |

`ScopeSpec`'s present `app: String` and `verified: bool` become the `App`/`Document` key with an `IdEvidence`; the
first-party matcher uses the same types (no second path).

## 3. Alternatives considered

| Alternative | Why not |
|---|---|
| A. Pin only `plugin.wasm` (today's T2 rule) | the manifest decides hosts and permissions and the catalogs decide spoken text; a user-writable directory needs both pinned |
| B. Trust a directory (path), not a digest | a rebuilt or replaced package would run silently; NVDA's failure mode |
| C. Signatures (author keys) instead of user pins | a private plugin has no publisher infrastructure; key management and revocation belong to the store, ADR-0020; a signature can be added beside the digest later |
| D. The daemon writes trust after a spoken yes/no prompt | needs a writable trust root inside the process that runs third-party code (TP-5), plus a prompt surface robust against injected input; deferred, QL-1 |
| E. Untrusted local packages run at T3 hedged (S4) | runs unreviewed code with nobody vouching; the hedged tier stays for store-reviewed packages (ADR-0020); QL-2 |
| F. Compile private plugins into a private daemon build | the owner's requirement excludes it; every user would need a toolchain and a fork |
| G. Plugin checks its own origin (`doc-url` + early return) | a bug or a lie leaks content; the host has the URL and must decide (TP-4) |
| H. Per-instance state kept for trusted T3 W lane | breaks PF-1 for code we cannot CI-test; LT-2 costs 3-9 µs per call |
| I. Ship `.gorca-addon` archives now | adds an unpacker (zip-slip, bombs) for no gain locally; `install` will accept archives with ADR-0020 through the same validator |
| J. Wait for P-0 `system-scopes` before any T3 | P-0 needs K0 data-only packages (M18a-3) and classifiers for SS-1/2/4 that a document scope never needs; SY-1 keeps the guarantee without it |
| K. (r2) Identify applications by AT-SPI name, toolkit, `app_id` or `comm` | self-reported; any process can claim any of them |
| L. (r2) Match Shell system dialogs by window role and modality (ADR-0026 SS-2 as written) | modality and role are self-reported; whole-process classification of the Shell is simpler and has no gap |
| M. (r2) Keep system-scope names in core | the ADR-0026 §2.8 lint forbids application names in core; a pinned first-party data package is the existing home for them, with no new trust path |
| N. (r2) Refuse T3 plugins on terminals altogether | terminals are a polish target and their plugins are wanted; SS-5 removes the one hazard (credential entry) and AP-2..AP-4 the storm and timing ones |
| O. (r2) One plugin scope spanning all processes of an application | crosses actor boundaries (one writer per peer) and would let one process's plugin state see another's nodes; per-peer scopes cost nothing with LT-2 |
| P. (r2) Detect `sudo` by prompt text ("password") | language- and program-specific; the echo signal is generic |

Not contested enough for a bake-off; LT-2's cost and SC-3's per-frame read are measured gates instead.

## 4. Consequences

- The owner's private plugin lives in `~/.local/share/gorca/plugins/<id>/`, trusted in his config, and never
  touches the repository or the binary.
- First-party pins gain coverage of manifests and catalogs; `pins.txt` changes format once.
- Every 0.x WIT bump makes local plugins `Incompatible` until rebuilt and re-trusted. Authors are told so by
  `list`, a spoken notice and the guide.
- Third-party application plugins (K1) arrive with 12f-12h; site plugins do not wait for them. A trusted app
  package installed earlier sits in `Trusted` (`awaiting-app-scopes`) and starts by itself when they land.
- r2 widens third-party exclusion to the whole Shell, portal consent dialogs, prompters and credential entry in
  terminals; third parties cannot polish the Shell (first-party only).
- Flatpak and interpreter-hosted applications become targets through `Flatpak` and `Desktop` evidence, amending
  ADR-0026's "sandboxed-unverified gets first-party only" rule, on the threat-model argument of §2.11.1.
- The identity helper gains a canonical-path field, desktop attestation and the `FG` request; it stays the only
  process reading `/proc` of other processes.
- While a terminal application is in credential entry, every T3 plugin on it pauses, including other tabs.
- Nested documents become opaque to T3 site plugins unless same-origin, which can hide content a plugin author
  expected (embedded same-site widgets on a sibling subdomain are a different origin). This is the browser's own
  boundary and is documented.
- The doc source gains a frame-origin read (one bounded IPC per nested document, background) and the mirror a
  per-node frame tag; the host's row view gains a generation check.
- Trust is CLI-only until QL-1 is answered: fine for the owner, a barrier for non-technical users later.

## 5. Metrics to validate

| Id | Metric | Target |
|---|---|---|
| TM-1 | scope-open match cost with 1 000 + 200 same-host site packages (G-17) | p99 ≤ 5 µs |
| TM-2 | daemon startup work for 1 000 trusted packages (manifest read + hash + index), background | ≤ 60 ms total, 0 on the key path |
| TM-3 | LT-2 fresh-instance overhead per W-lane call (instantiate + drop) | p99 ≤ 15 µs on the dev host under `quiet-host.sh` off and on |
| TM-4 | keypress → speech p99 with 8 trusted T3 site plugins active on the focused document vs none | ΔP99 ≤ 0.3 ms (ADR-0026 benign gate) |
| TM-5 | tamper detection (G-6 over every file and 1 000 random byte flips) | 100 % `Changed`, 0 runs of changed code |
| TM-6 | log leak (G-11 marker over a 10 min fuzzed session) | 0 occurrences |
| TM-7 | first-activation time of a trusted package with a warm `.cwasm` cache (SB-2) | ≤ 2 ms off the key path |
| TM-8 | (r2) identity with evidence class per new peer, through the helper | p99 ≤ 5 ms, off the key path |
| TM-9 | (r2) SS-5 entry: T3 jobs dispatched to the terminal after the first non-echoed key | 0 after the second key in 1 000 `read -s` runs |
| TM-10 | (r2) `FG` request cost per Enter in a terminal | p99 ≤ 1 ms helper time, never on the key path |
| TM-11 | (r2) classifier false-ordinary rate over a recorded desktop session (Shell, prompters, portals, gorca) | 0 |

## 6. Owner answers and open questions

**Answered 2026-10-27** (all as recommended, `docs/decisions.md`):

- **QL-1** CLI only in M18a-12; a later settings surface calls the same `trust_store` writer outside the sandbox.
- **QL-2** No "limited" level now; the record's `level` leaves room.
- **QL-3** *Superseded*: application-scoped third-party plugins are designed now (§2.11), not refused.
- **QL-4** `report.addon_found` default on, once per (id, digest) per session.
- **QL-5** Id rule `[a-z0-9-]+(\.[a-z0-9-]+)+`, author-chosen, no registry until the store.
- **QL-6** SPS value cap `0.5` for user-trusted plugins (LT-1).
- **QL-7** First-party pins on the PD-1 package digest (done in 12a).
- **QL-8** SDK from the binary, MIT OR Apache-2.0, no crates.io before `gorca:ext@1.0`.
- **QL-9** `http` origins allowed, flagged in review.

**Open (r2), with recommendations:**

- **QL-10 Flatpak evidence is T3-grade** for site and app plugins (amends ADR-0026's sandboxed-unverified rule).
  Recommended: **yes**; forging it yields only the forger's own content (§2.11.1).
- **QL-11 Desktop attestation** for interpreter-hosted applications (system `.desktop` only). Recommended: **yes**;
  without it, GNOME applications written in JavaScript or Python cannot have third-party plugins.
- **QL-12 The whole Shell process and the portal consent dialogs are system scopes** for every third party (wider
  than ADR-0026 SS-2). Recommended: **yes**.
- **QL-13 SS-5 pauses T3 plugins on all tabs** of a terminal application during credential entry. Recommended:
  **yes**; a per-tab answer needs a pty mapping that AT-SPI does not give.
- **QL-14 `ssh` is not on the credential-program list** (its prompts are caught by the no-echo signal; a whole
  remote session is not a prompt). Recommended: **yes**.

**Verification items (not owner questions):** V-1 the flatpak proxy-peer rule (AS-4) on a real flatpak before 12g
merges; V-2 the list contents of `scopes.toml` against the Shell, the prompter packages and the portal back ends in
12f; V-3 GTK4 and Qt export of `AccessibleId` for AP-8.

## 7. Invariants (summary)

- I-L1 No local package code is compiled or run unless its full PD-1 digest equals the user's trust record.
- I-L2 Every byte the host uses from a package was read once and is covered by the digest it verified.
- I-L3 A T3 site plugin never receives a row, read result or handle from a document generation, origin or nested
  frame outside its manifest's origins.
- I-L4 No T3 code runs in SS-0..SS-5; an application scope is `Ordinary` for T3 only when `gorca.system-scopes` is
  loaded and classifies it so, and (until 12h) it contains no terminal node.
- I-L5 The daemon never writes the trust record.
- I-L6 No log line contains a URL, host, node content, fact value or guest message of a T3 plugin.
- I-L7 Trust changes facts, never input power (ADR-0028 §2.4): a user-trusted package has exactly the T3 key,
  action and output rules.
- I-L8 (r2) A T3 app plugin never receives a row, read result or handle owned by a peer other than its scope's
  peer, or from an embedded document.
- I-L9 (r2) Application identity is never taken from self-reported data; system-scope classification rests only on
  `Exe`, `Snap` or `Flatpak` evidence, uid and per-node state, and fails closed.
- I-L10 (r2) While a terminal application is in credential entry, no T3 job, output, binding or warm touches it.

## 8. Changelog

- r1 (2026-10-27): first version.
- r2 (2026-10-27): Accepted. Owner answers QL-1..QL-9 recorded; QL-3 superseded by §2.11 (application-scoped
  third-party plugins: identity evidence and selectors, per-peer scopes and foreign boundaries, system scopes
  SS-0..SS-5 with the `gorca.system-scopes` data package, SS-5 credential entry in terminals, AP-1..AP-8, manifest
  delta against 12a). Slices 12f-12h and gates G-18..G-28 added; 12b carries the types for both scope kinds; SC-4,
  SC-6, SY-1, SY-2 and the §2.5 table updated; new QL-10..QL-14.
