# Math and immersive representation (research preview)

gorca 0.6.0 includes an opt-in research preview of richer reading representations based on the
deferred representation study and the typed weighted-graph accessibility model (ADR-0036). It is
not a new reading mode and it does not change normal speech, braille, focus, browse or review
output. It adds explicit commands that (a) tell you what the current scope contains and what your
currently enabled output channels can and cannot convey, (b) let you jump to the nearest covered
alternative through the existing review and chooser interface, and (c) optionally open a RAM-only
list of related content blocks.

The preview is **off by default**, needs a gorca restart to enable, is forced off in safe mode,
and is not default-on: no user study has been run yet, and the model behind it is heuristic in
its tables and lexical in its related vectors. The preview never turns speech or braille on, off
or into a different format, and it adds no automatic announcements.

- Settings reference: [`docs/config-reference.md`](../config-reference.md#experimental-representation-preview)
- Design record: [`docs/adr/0036-math-representation-preview.md`](../adr/0036-math-representation-preview.md)
- Acceptance checklist: [`docs/plan/checklists/representation.md`](../plan/checklists/representation.md)

## Enable the preview

The preview lives in schema 10 under `[experimental]`:

```toml
[experimental]
representation = true   # coverage summary, coverage chooser, nearest covered alternative
related = true          # optional; RAM-only related index and Related chooser
# summaries = false     # reserved for a later extractive gist (R4b)
# map_surface = false   # reserved; accepted with no effect in 0.6.0
```

Each key is a `Base` privacy setting with restart semantics: edit the global file and restart
gorca (the settings app and `gorca ctl` show the keys; a live change does not take effect until
restart). `related` only works when `representation` is also true. `gorca config check` warns
when a dependent key is set without its parent, but never fails startup. In safe mode
(`--safe-mode` or the automatic safe-mode marker) all four effective values are forced off while
the configuration file stays editable; gorca logs one info line and starts no preview worker. A
schema 9 configuration migrates to schema 10 as a stamp-only edit that keeps comments, unknown
keys and values.

The preview commands have **no default key bindings**. Find them in the command list
(`input.command_list`, or learn mode) and bind them yourself in `[keymap.<context>]` or with
`gorca ctl`, for example:

```sh
gorca ctl commands bind global "gorca+alt+c" info.coverage
```

Pick an unused chord: a user-bound non-gorca chord is grabbed only while the corresponding
preview flag is open, and while it is closed the key reaches the application. Invoking a preview
command while its flag is off answers "preview disabled" and does nothing.

| Command | What it does | Contexts |
|---|---|---|
| `info.coverage` | Speak the orientation summary of the current scope; press twice for role-class counts and the nearest covered alternative of the current node. | Focus, Browse, Review |
| `browse.coverage_list` | Open the "Scope coverage" chooser over the current scope. | Focus, Browse, Review |
| `browse.coverage_alternative` | Jump to the current node's nearest covered alternative and speak the destination through the normal review presentation. | Focus, Browse, Review |
| `browse.related` | Open the "Related here" chooser for the current node or block (needs `representation` and `related`). | Focus, Browse, Review |
| `browse.gist` | Planned extractive gist; reports "not available yet". | Focus, Browse, Review |

## Coverage summary and orientation

`info.coverage` reports a compact summary of the current scope:

> document: 120 nodes, 85 covered, 10 partial, 20 uncovered, 5 unknown

The scope is chosen from where you are: browse mode and a document review node use that
document; a native review node uses its window surface; Review on the desktop uses the desktop;
Focus uses the focused window surface (or the desktop when no window surface is focused). If no
scope is available it says "no coverage available".

The statuses mean:

- **Covered** — the scope content can mostly be conveyed by the output channels that are active
  now (currently speech and/or braille; layout has no gorca output channel in 0.6.0).
- **Partial** — some, but not most, of the requirement is met by the active channels.
- **Uncovered** — the active channels convey none of the requirement; for example an
  undescribed figure, which requires a visual/layout channel.
- **Unknown** — the node's states were never fetched. Unknown is not proof of a missing
  description: a fetched node with an empty description is scored as uncovered, while an
  unfetched node stays unknown.
- **Redacted/structural** — redacted and structural container nodes are not counted as content
  gaps and never appear in the chooser; redacted content remains readable and navigable as
  before.

If no output channel is active (speech off/muted and no ready braille display), the summary adds
"no active output channel" instead of presenting that as a content failure. If the scope was
larger than the graph snapshot limit (50 000 nodes), it adds "truncated scope" and counts cover
the built prefix.

A second press of `info.coverage` adds role-class counts (text content, code, table structure,
math, described figure, figure with name only, undescribed figure, fallback text) and, when the
current node is Partial, its nearest covered alternative as a relation word, label and role (for
example "nearest described by alternative: ..."); otherwise it says "no covered alternative"
(ADR-0036 r1.1 defines the nearest covered alternative for Partial nodes only).

The first request for a scope builds the derived field on a background worker. If it is not
ready yet, the command says "coverage not ready yet" and warms the cache; it never speaks the
result later on its own. A failed build says "coverage unavailable". When the next command runs
after the build completes, the summary is spoken and rendered to braille if braille is active,
through the same presentation pipeline as every other gorca message.

## Coverage chooser and nearest covered alternative

`browse.coverage_list` opens the "Scope coverage" chooser with categories in this order:
**Uncovered**, **Partial**, **Unknown**, **Covered**. Empty categories are omitted once the scope
is ready; a cold scope opens with the categories present while the build runs. Items show the
node's normal live label and role plus its status word, never a numeric score. The chooser
supports the usual type-to-filter and paging. Pressing Enter on an item moves to that node
through the normal review/browse destination and speaks it like any other jump; the chooser
closes. Secret, redacted and structural entries are never listed, and a target that disappeared
or became secret before activation is refused.

`browse.coverage_alternative` jumps directly to the precomputed nearest covered alternative of
the current node (at most two hops through the graph, preferring semantic relations such as
described-by, labelled-by and controls over containment and sequence/geometry). It is an
explicit command: the destination is spoken through the normal review presentation, with no new
wording or score. It answers "no covered alternative" when the node is already Covered,
Uncovered, redacted, unknown or structural, or has no precomputed alternative; cold or failed
scopes answer "coverage not ready yet" or "coverage unavailable".

The field math is exact integer arithmetic: requirements and channel availability are per-mille
integers, coverage is fixed-point with 0 and 1 exact, and rounding is round-half-up. The
channel-optimisation diagnostic in the design (mean-normalised objective over the presentable
layer) is diagnostic only, never spoken and never applied to speech or braille settings.

## Related content

With `representation = true` and `related = true`, `browse.related` opens the "Related here"
chooser for the current content node or block. Candidates are eligible content blocks in the
same scope; the query is the current block's text vector and blocks with the same content key
are excluded. Ranking fuses three lists by weighted reciprocal rank: text cosine, structure
cosine and graph proximity of at most two hops over positive-accessibility edges. Labels and
roles are resolved from the live document or mirror when the chooser pages, never stored in the
index. Enter jumps to the selected block and speaks it through the normal destination
presentation; scores and cosines are never spoken.

Boundary outcomes are explicit: "no related content" when the current node is the desktop, has
no eligible text vector or is outside the index; "related index partial" before the list when
the scope was truncated or the RAM store cap prevented encoding everything; "related
unavailable" when the worker failed or the related feature is unusable.

The related index is built on demand for the active scope: eligible nodes get a deterministic
hashed n-gram text vector (256 dimensions) and structure vector (64 dimensions) after
eligibility is checked. There is no model, no network, no sidecar and no pretrained vocabulary.

## What is spoken and brailled

All preview output is an explicit result of an explicit command, composed through the existing
presentation pipeline: counts and status/role/relation words only, no `phi`, `psi`, `M*`, cosine
or rank numbers, and no hidden ranking in normal reading. Braille receives the same presentation
through the existing braille renderer when a display is ready. There are no ambient or automatic
preview announcements, no new `report.*` keys, and no mode change: coverage and related are
ordinary chooser sources and use the existing chooser JumpTo effect.

The preview never enables, disables, mutes, reformats or reconfigures speech or braille.
Channel availability is read from the live speech and braille state; the design's channel
diagnostic is advisory only and is not written back to settings. Normal reading, alerts, find,
review and browse output are untouched whether the flags are off or on.

## Privacy and data

- **Field (coverage):** built only from the graph snapshot's text-free node features (role,
  flags, depth, lengths, structure) with the existing redaction rules already applied. It stores
  no raw text, no accessible names, no hashes and no timestamps. Redacted and structural nodes
  are not listed in the coverage chooser, are never described as content gaps and are excluded
  from the summary's counted content nodes; secret or sensitive content is masked fail-closed; edges
  incident to redacted nodes have zero accessibility weight. The field cache is in RAM (up to
  32 MiB, LRU) and is cleared
  when a scope closes, an application goes away, privacy state changes, a revocation or masking
  occurs, or the preview restarts.
- **Related (vectors):** eligibility is checked before any normalisation, hash or key is derived.
  Password roles and their subtrees are excluded including their name; editable text content is
  excluded (the accessible name/description of an editable field itself may be used only where
  the existing rules allow); sensitive applications, private/incognito windows and modal secret
  prompts are excluded; terminal content is excluded in 0.6.0; secret lines caught by the X-11
  filter are dropped before hashing; redacted nodes are excluded; unfetched/unknown nodes get no
  vector. The session key is 32 random bytes read from `/dev/urandom` at process start (a
  deterministic fallback is used only if that read fails), kept only in RAM and zeroised on
  drop. Vectors live only in RAM in a bounded store (96 MiB logical accounting across cached
  scopes, LRU eviction, partial-index disclosure when full; see Known limitations for the
  measured physical RSS) and are dropped on scope close,
  privacy epoch bump or revocation. Nothing is written to disk, no sockets or models are opened,
  no network call is made, and no text, key or vector is logged; diagnostics expose counts and
  byte sizes only.
- **Field export:** the JSONL export is text-free and never contains keys or hashes. It is a
  local file you ask for explicitly; the `--out` file is created with mode 600. Redacted nodes
  keep role and structure with zero requirement/coverage and `status: "redacted"`.

## Diagnostics and export

With the preview enabled, diagnostics counters appear as `repr_*` in `gorca ctl status` and in
`counters.toml` (and the diagnostics bundle): field builds/hits/misses/failures/stale drops/
evictions, node/edge/byte counts, build p99 in milliseconds, `repr_safe_off`, and the related
counters (builds, queries, failures, vector entries and bytes, encode failures, keys blocked,
revocations). They carry no content, text, keys or vector values.

The offline field dump is:

```sh
gorca debug field-export --fixture PATH [--scope surface:<c>:<s>:<l>|doc:<id>|desktop] \
  [--format jsonl] [--out PATH] [--max-nodes N] [--state-dir DIR]
```

It reads a graph snapshot fixture (the same fixture format as `gorca debug graph-export`),
builds the presentation field with speech and braille active and layout inactive, and writes
deterministic `gorca.field.v1` JSONL: a header line with scope, revision, epoch, truncation flag,
table and field versions, channel mask, availability and context; node lines with role, depth,
redacted flag, requirement vector, coverage, status, class and optional alternative; and edge
lines with from/to, edge kind, weight and edge accessibility. The same fixture and parameters
produce byte-equal output, with no timestamps. In 0.6.0 field export is **fixture-only**: there
is no live-scope source attached to the short-lived CLI, and running it without `--fixture`
fails with a message naming the flag rather than guessing at the live desktop.

The pure `gorca-represent` crate also exposes structured `explain`/`explain_node` diagnostics
(scope metadata, counts, configuration diagnostic and per-node requirement/coverage/status/
class/alternative) for tests and tooling. There is no separate user-facing `explain` command in
0.6.0, and no score or channel diagnostic is ever spoken.

## Known limitations

- **Heuristic tables.** Requirement and edge-weight tables (`req.v1`, `wt.v1`) and the
  thresholds `theta = 0.5`, `lambda = 0.15` are heuristic priors, not calibrated against
  user data. Misclassification is possible on virtualised lists, name-only figures, CSS
  backgrounds, JSON/ARIA roles and unfetched states. A table change is a versioned data change
  with new golden tests, and calibration on a fixture corpus is required before any default-on.
- **Lexical related vectors.** `HashNgramV1` is a deterministic hashed word unigram/character
  trigram encoder: it captures surface spelling, not meaning, synonyms or cross-language
  semantics. On the 60-query ru+en quality corpus the aggregate gate passes (hashed MRR@10
  0.9477, P@5 0.6267; lexical baseline 0.8684, 0.5533), and the regression floors are pooled
  P@5 >= 0.60, English >= 0.60 and Russian >= 0.55. Russian P@5 alone is 0.5733, below the 0.60
  target (English 0.6800); this risk is accepted for the research preview, not solved.
- **Related memory is logical, not RSS.** The 96 MiB cap is logical store accounting: at the
  cap the store is charged 100,662,744 B (552 B under budget) deterministically, but measured
  process RSS/VmHWM is ~124.3–124.5 MiB (+~28.5 MiB allocator/Arc/posting-map overhead) and
  glibc retains ~124.5 MiB after the store is dropped; the LRU soak stayed bounded with no
  growth past ~130.7 MiB. The field cache cap (32 MiB) and the 50 000-node graph snapshot cap
  also bound live use. Treat the 96 MiB figure as store accounting, not as a process RSS
  ceiling.
- **Related scope limits.** The related index is built over the graph snapshot, which is
  truncated at 50 000 nodes (50 000 measured entries: 54.8 MB store / 64.8 MB accounted, so a
  live scope cannot reach the full 96 MiB store cap; the cap is verified directly on the
  store). The production related build deadline is 800 ms: cold 2k builds in 59–66 ms (p95),
  but measured 30k builds took 935–944 ms and 50k took 1,556 ms with the deadline extended to
  120 s, so oversized scopes time out and show "related unavailable" instead of a partial list.
  Practical related scopes are well below 30 000 blocks in 0.6.0.
- **R-9 load sensitivity.** On the shared host (powersave governor, loadavg ~1.4–2.8) the
  100k exact scan measured 6.07 ms p99 (gate <= 10 ms) and the 10k scan 0.818 ms; an earlier
  gates run under heavier load measured 14.948 ms p99 and failed, so the 100k scan budget is
  load-sensitive and not guaranteed on an arbitrary loaded desktop.
- **Exact candidate blocks.** Related candidates are individual eligible content blocks ranked
  by an exact linear scan over all blocks; there is no section-level grouping, no multi-scale
  block embedding and no approximate index (HNSW/ANN is deferred). The text view is truncated at
  4096 Unicode scalars before hashing.
- **Uncovered alternatives.** ADR-0036 r1.1 rules that under the literal edge-accessibility
  formula (`psi = 0` on any edge incident to an `Uncovered` node with `phi = 0`) the precomputed
  nearest covered alternative is defined for `Partial` nodes only (including paths through
  transparent structural containers); `Uncovered` nodes answer "no covered alternative" in
  0.6.0, and a separately scored structural fallback for them is deferred to 0.6.x.
- **Field export is fixture-only**; a live-scope source is not wired (the same open item as
  `gorca debug graph-export`). `browse.gist` and `experimental.summaries` are reserved and
  planned; `experimental.map_surface` has no effect in 0.6.0.
- **No automatic channel changes.** The preview reports what the current channels can convey;
  it never switches channels or changes speech/braille settings, and its optimisation diagnostic
  is never applied.
- **Deferred work.** ONNX/`gorca-perceive` sidecar and e5 semantic find, OCR/SigLIP/pixel
  capture, SOM/MapSurface, HNSW/ANN, label memory/persistence, RDF/OWL/SHACL, FLF/DLF output
  switching, extractive gist (R4b), personalisation and a blind-user study for default-on are
  all outside 0.6.0. Preview stays opt-in until a proper study is done.

## Where the code lives

The pure math and field tables are in `crates/gorca-represent` (with a Python reference under
`tools/research/representation/`); the related vectors and RAM store are in
`crates/gorca-vector` and `crates/gorca-features`; the core worker, cache, commands and chooser
sources are in `crates/gorca-core/src/representation/` and
`crates/gorca-core/src/chooser/sources/{coverage,related}.rs`; the offline export is
`crates/gorca-daemon/src/field_export.rs`. Tests are in the crates and in
`crates/gorca-core/tests/related_quality.rs`; the quality corpus is
`crates/gorca-testkit/fixtures/related_quality.json`.
